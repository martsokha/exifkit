//! The IFD walker: reads a TIFF block into an [`Exif`], following IFD
//! pointers with an explicit stack, a visited set and resource limits, so it
//! always terminates and memory stays linear in the input.

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ops::Range;

use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics, Limit};
use crate::exif::{Exif, MakerNoteOrigin, SourceLayout};
use crate::ifd::{Entry, Ifd, IfdKind, Owner, Rank};
use crate::ranges::{merge_ranges, subtract};
use crate::read::ExifReader;
use crate::tag::{Namespace, Role, Tag};
use crate::tiff::{Header, RawEntry, RawIfd, View, table_len};
use crate::value::{FromValue, Value};

/// Bad entries after which the rest of an IFD is treated as garbage.
pub(super) const MAX_BAD_ENTRIES: usize = 10;

/// An IFD waiting to be read.
#[derive(Debug, Clone, Copy)]
struct Task {
    kind: IfdKind,
    parent: Option<IfdKind>,
    offset: u32,
    depth: u8,
}

/// Why an entry's value was not read. Either way it was reported.
#[derive(Debug, Clone, Copy)]
enum Unread {
    /// The entry is bad: its value lies out of bounds, or its size
    /// overflows.
    Bad,
    /// A limit refused the value: the metadata cap or the allocation budget.
    Limit,
}

/// What [`Walker::admit`] reads, which decides how a refusal is reported.
#[derive(Debug, Clone, Copy)]
enum Admitted {
    /// The value of `tag`, in the entry at offset `at`.
    Entry { tag: Tag, at: u32 },
    /// The IFD1 JPEG thumbnail.
    Thumbnail,
}

/// The SubIFD numbers handed out, in visit order, and where each hangs.
#[derive(Default)]
struct SubIfdSlots {
    /// The number the next SubIFD gets.
    next: u16,
    /// For each SubIFD number handed out, where it hangs. Used to renumber
    /// SubIFDs canonically.
    slots: BTreeMap<u16, Slot>,
    /// How many SubIFD numbers each parent has been handed.
    per_parent: BTreeMap<IfdKind, usize>,
}

impl SubIfdSlots {
    /// How many SubIFDs `parent` has, across all its `SubIFDs` tags.
    fn count(&self, parent: IfdKind) -> usize {
        self.per_parent.get(&parent).copied().unwrap_or(0)
    }

    /// Hands out the next SubIFD number, for a child of `parent`; `None`
    /// once the numbers run out.
    fn assign(&mut self, parent: IfdKind) -> Option<u16> {
        let number = self.next;
        let next = number.checked_add(1)?;
        // Index among all of this parent's SubIFDs, across every SubIFDs
        // tag it has (a duplicate tag adds a second list).
        let count = self.per_parent.entry(parent).or_insert(0);
        let index = u16::try_from(*count).unwrap_or(u16::MAX);
        *count = count.saturating_add(1);
        self.slots.insert(number, Slot { parent, index });
        self.next = next;
        Some(number)
    }
}

/// Where a SubIFD hangs: its parent, and its index in the parent's
/// `SubIFDs` lists.
#[derive(Debug, Clone, Copy)]
struct Slot {
    parent: IfdKind,
    index: u16,
}

/// Where things sat in the source block, for the writer: the ranges the
/// model fully accounts for, the MakerNote, the thumbnail and the
/// `OffsetSchema`.
struct LayoutTracker {
    /// The block's length, as a TIFF offset (saturated at `u32::MAX`).
    len: u32,
    free: Vec<Range<u32>>,
    /// The MakerNote data read, which the model references but the writer
    /// does not rewrite from it, so it is not in `free`.
    maker_notes: Vec<Range<u32>>,
    /// Each IFD's first out-of-line MakerNote's range.
    maker_note_candidates: BTreeMap<IfdKind, Range<u32>>,
    /// Each set's `OffsetSchema`, by its owner: a page's MakerNote moved
    /// apart from IFD0's, so its schema is its own.
    offset_schemas: BTreeMap<Owner, i32>,
    thumbnail_at: Option<u32>,
}

impl LayoutTracker {
    /// A tracker for a block of `len` bytes.
    fn new(len: usize) -> Self {
        Self {
            len: u32::try_from(len).unwrap_or(u32::MAX),
            free: Vec::new(),
            maker_notes: Vec::new(),
            maker_note_candidates: BTreeMap::new(),
            offset_schemas: BTreeMap::new(),
            thumbnail_at: None,
        }
    }

    /// Records a source range the model fully accounts for. Its ends are
    /// saturated at `u32::MAX`, as TIFF offsets.
    fn account(&mut self, span: Range<u64>) {
        if let Some(range) = self.clamp(span) {
            self.free.push(range);
        }
    }

    /// Records the source range of MakerNote data.
    fn account_maker_note(&mut self, span: Range<u64>) {
        if let Some(range) = self.clamp(span) {
            self.maker_notes.push(range);
        }
    }

    /// The part of `span` within the block, as TIFF offsets, if any: an
    /// IFD cut short by the end of the block still covers what it has.
    fn clamp(&self, span: Range<u64>) -> Option<Range<u32>> {
        let clamp = |at: u64| u32::try_from(at).unwrap_or(u32::MAX).min(self.len);
        let (start, end) = (clamp(span.start), clamp(span.end));
        (start < end).then_some(start..end)
    }

    /// Renames the IFDs the MakerNote candidates and schemas sit in, after
    /// SubIFDs are renumbered.
    fn remap(&mut self, remap: impl Fn(IfdKind) -> IfdKind) {
        let candidates = core::mem::take(&mut self.maker_note_candidates);
        self.maker_note_candidates = candidates.into_iter().map(|(k, v)| (remap(k), v)).collect();
        let schemas = core::mem::take(&mut self.offset_schemas);
        self.offset_schemas = schemas
            .into_iter()
            .map(|(owner, schema)| (remap(owner.kind()).owner(), schema))
            .collect();
    }

    /// The layout of the source, and the MakerNotes the writer tracks, one
    /// per set among those in `ifds`, each with its set's `OffsetSchema`.
    fn finish(
        self,
        ifds: &BTreeMap<IfdKind, Ifd>,
    ) -> (SourceLayout, BTreeMap<Owner, MakerNoteOrigin>) {
        let maker_notes = self.choose_maker_notes(ifds);
        let layout = SourceLayout {
            len: self.len,
            free: merge_ranges(self.free),
            thumbnail: self.thumbnail_at,
            referenced: None,
            limit: None,
        };
        (layout, maker_notes)
    }

    /// Picks the MakerNote the writer tracks in each set: the set's Exif
    /// IFD's, else the one in its first IFD in canonical order. The choice
    /// depends only on the model, never on where IFDs sat in the file, so it
    /// survives a write.
    fn choose_maker_notes(
        &self,
        ifds: &BTreeMap<IfdKind, Ifd>,
    ) -> BTreeMap<Owner, MakerNoteOrigin> {
        let order = |kind: IfdKind| {
            (
                u8::from(kind != IfdKind::Exif(kind.owner())),
                kind.read_order(),
            )
        };
        let mut chosen: BTreeMap<Owner, MakerNoteOrigin> = BTreeMap::new();
        for (&ifd, range) in self
            .maker_note_candidates
            .iter()
            .filter(|(kind, _)| ifds.contains_key(kind))
        {
            let owner = ifd.owner();
            if chosen
                .get(&owner)
                .is_none_or(|held| order(ifd) < order(held.ifd))
            {
                let origin = MakerNoteOrigin {
                    ifd,
                    range: range.clone(),
                    offset_schema: self.offset_schemas.get(&owner).copied(),
                };
                chosen.insert(owner, origin);
            }
        }
        chosen
    }
}

/// Walks the IFD graph with an explicit stack, a visited set and resource
/// limits, so it always terminates and memory stays linear in the input.
pub(super) struct Walker<'a, 'o> {
    reader: View<'a>,
    options: &'o ExifReader,
    diagnostics: Diagnostics,
    visited: BTreeMap<u32, IfdKind>,
    ifds: BTreeMap<IfdKind, Ifd>,
    stack: Vec<Task>,
    /// What the walk may spend: IFDs to read and bytes to decode.
    budget: Budget,
    /// How many bytes the walk has decoded, as charged against the budget.
    allocated: usize,
    /// Set once a limit stops the walk: the allocation budget runs out, or
    /// the IFD count reaches its limit.
    stopped: bool,
    sub_ifds: SubIfdSlots,
    thumbnail: Option<Vec<u8>>,
    layout: LayoutTracker,
}

/// What the walks of one file may still spend: IFDs to read and bytes to
/// decode, as [`Limits`] allow. A file whose Exif data is in several blocks (a
/// Canon CR3's) shares one across their walks, so its limits hold for the file,
/// not for each block.
///
/// [`Limits`]: crate::Limits
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Budget {
    /// IFDs left to read.
    ifds: usize,
    /// Bytes left to decode.
    alloc: usize,
}

impl Budget {
    /// The budget `options` allow for Exif data of `len` bytes.
    pub(crate) fn new(options: &ExifReader, len: usize) -> Self {
        Self {
            ifds: usize::from(options.limits.max_ifds),
            alloc: options.limits.alloc_budget(len),
        }
    }

    /// Takes `bytes` from the bytes left to decode, or nothing (returning
    /// `false`) if they do not fit.
    #[cfg(feature = "cr3")]
    pub(crate) fn take(&mut self, bytes: usize) -> bool {
        match self.alloc.checked_sub(bytes) {
            Some(left) => {
                self.alloc = left;
                true
            }
            None => false,
        }
    }
}

impl<'a, 'o> Walker<'a, 'o> {
    /// A walk of `reader` that may spend `budget`.
    pub(super) fn new(reader: View<'a>, options: &'o ExifReader, budget: Budget) -> Self {
        Self {
            reader,
            options,
            diagnostics: Diagnostics::default(),
            visited: BTreeMap::new(),
            ifds: BTreeMap::new(),
            stack: Vec::new(),
            budget,
            allocated: 0,
            stopped: false,
            sub_ifds: SubIfdSlots::default(),
            thumbnail: None,
            layout: LayoutTracker::new(reader.len()),
        }
    }

    /// Walks the IFDs from the first, at `first`, read as an IFD of kind
    /// `root`: IFD0 for a TIFF block, or another for a block that holds one
    /// IFD on its own (a Canon CR3 file's Exif and GPS IFDs). Returns what
    /// is left of the budget too.
    pub(super) fn run(mut self, first: u32, root: IfdKind) -> (Exif, Diagnostics, Budget) {
        self.stack.push(Task {
            kind: root,
            parent: root.default_parent(),
            offset: first,
            depth: 0,
        });
        while let Some(task) = self.stack.pop() {
            if self.stopped {
                break;
            }
            self.visit(task);
        }
        self.renumber_sub_ifds();
        // The ranges the data references cover, charged like any decoded
        // value; past the budget, none are recorded, and a write keeps only
        // what the model references.
        let count = self.ifds.values().map(Ifd::reference_count).sum::<usize>();
        let track = self.charge(
            count.saturating_mul(core::mem::size_of::<Range<u32>>()),
            IfdKind::Primary,
        );
        let len = self.layout.len;
        let maker_notes = merge_ranges(core::mem::take(&mut self.layout.maker_notes));
        let (mut layout, tracked) = self.layout.finish(&self.ifds);
        let mut exif = Exif {
            byte_order: self.reader.byte_order(),
            ifds: self.ifds.into_values().collect(),
            thumbnail: self.thumbnail,
            layout: None,
            maker_notes: tracked,
            // The reader marks a TIFF file's model once it knows it is one.
            pixels: crate::exif::Pixels::Elsewhere,
        };
        // Without the references, or with data a limit left unread, what is
        // unreferenced is unknown.
        let limit = self.diagnostics.iter().find_map(|d| match d.kind {
            DiagnosticKind::LimitExceeded(limit) => Some(limit),
            _ => None,
        });
        if track {
            let referenced = exif.referenced(len);
            // Telling zeros from data reads the gaps, as much as a block may
            // hold, so a stream is not read whole.
            let mut budget = self.options.limits.max_metadata;
            let gaps = if limit.is_some() {
                Vec::new()
            } else {
                unreferenced(len, &layout.free, &referenced, &maker_notes)
            };
            for gap in gaps
                .into_iter()
                .filter_map(|gap| nonzero(self.reader, gap, &mut budget))
            {
                let len = gap.end - gap.start;
                self.diagnostics
                    .push(Diagnostic::new(DiagnosticKind::UnreferencedData { len }).at(gap.start));
            }
            layout.referenced = Some(referenced);
        }
        layout.limit = limit;
        exif.layout = Some(layout);
        let left = Budget {
            ifds: self.budget.ifds.saturating_sub(self.visited.len()),
            alloc: self.budget.alloc.saturating_sub(self.allocated),
        };
        (exif, self.diagnostics, left)
    }

    /// Renumbers SubIFDs densely, in tree order: by parent, then by index in
    /// the parent's `SubIFDs` list. Numbers no longer depend on file layout
    /// or on pointers that failed, so they survive a write and read back.
    fn renumber_sub_ifds(&mut self) {
        // A SubIFD's place in the tree, from the top: the IFD its branch
        // starts at, then each step down, a SubIFD by its index in its
        // parent's list and an Exif, GPS or Interoperability IFD by its
        // place in its owner's set.
        let path = |mut kind: IfdKind| {
            // Parents always got their number before their children, so this
            // walks strictly downwards; the bound is just a backstop.
            let mut path = Vec::new();
            for _ in 0..=u16::MAX {
                if let IfdKind::SubIfd(n) = kind {
                    let Some(Slot { parent, index }) = self.sub_ifds.slots.get(&n).copied() else {
                        break;
                    };
                    // Past every owner's place: a step down, not a top.
                    path.push(Rank {
                        owner: u8::MAX,
                        index,
                        member: 0,
                    });
                    kind = parent;
                } else if let Owner::SubIfd(n) = kind.owner()
                    && kind != IfdKind::SubIfd(n)
                {
                    path.push(Rank {
                        owner: u8::MAX,
                        index: 0,
                        member: kind.read_order().member,
                    });
                    kind = IfdKind::SubIfd(n);
                } else {
                    path.push(kind.read_order());
                    break;
                }
            }
            path.reverse();
            path
        };
        let mut subs: Vec<(Vec<Rank>, u16)> = self
            .ifds
            .keys()
            .filter_map(|kind| match kind {
                IfdKind::SubIfd(n) => Some((path(*kind), *n)),
                _ => None,
            })
            .collect();
        subs.sort();
        let renumbered: BTreeMap<u16, u16> = subs
            .iter()
            .enumerate()
            .filter_map(|(new, (_, old))| Some((*old, u16::try_from(new).ok()?)))
            .collect();
        let remap = |kind: IfdKind| kind.map_sub_ifd(|n| renumbered.get(&n).copied().unwrap_or(n));
        let ifds = core::mem::take(&mut self.ifds);
        for (kind, mut ifd) in ifds {
            let kind = remap(kind);
            ifd.kind = kind;
            ifd.parent = ifd.parent.map(remap);
            self.ifds.insert(kind, ifd);
        }
        // Everything else that names a SubIFD must follow.
        self.layout.remap(remap);
        self.diagnostics.remap(remap);
    }

    /// Reports `kind` in IFD `ifd`, at offset `at`.
    fn report_at(&mut self, kind: DiagnosticKind, ifd: IfdKind, at: u32) {
        self.diagnostics
            .push(Diagnostic::new(kind).in_ifd(ifd).at(at));
    }

    /// Reports `kind` for `tag` in IFD `ifd`, at offset `at` if one is given.
    fn report_tag(&mut self, kind: DiagnosticKind, ifd: IfdKind, tag: Tag, at: Option<u64>) {
        let mut diagnostic = Diagnostic::new(kind).in_ifd(ifd).for_tag(tag);
        diagnostic.offset = at;
        self.diagnostics.push(diagnostic);
    }

    /// Charges `bytes` against the allocation budget. Once the budget is
    /// exhausted the walk stops.
    fn charge(&mut self, bytes: usize, kind: IfdKind) -> bool {
        self.allocated = self.allocated.saturating_add(bytes);
        if self.allocated <= self.budget.alloc {
            return true;
        }
        if !self.stopped {
            self.stopped = true;
            self.diagnostics
                .push(Diagnostic::new(DiagnosticKind::LimitExceeded(Limit::Alloc)).in_ifd(kind));
        }
        false
    }

    /// Reads the IFD `task` points at, then queues the next in its chain.
    fn visit(&mut self, task: Task) {
        let Some(raw) = self.open(task) else {
            return;
        };
        let Task {
            kind,
            parent,
            offset,
            depth,
        } = task;
        let mut ifd = Ifd::new(kind);
        ifd.parent = parent;
        ifd.offset = Some(offset);
        // The pointers the entries queue sit above the next IFD in the
        // chain, so each IFD's own subtree is walked before the next page's:
        // an IFD two sets share goes to the first in order, IFD0's first.
        let mark = self.stack.len();
        let Some(thumbnail) = self.read_entries(&mut ifd, &raw, task) else {
            return;
        };
        // Its own Exif, GPS and Interop IFDs are walked before its SubIFDs
        // (on top of the stack, in the order found), whatever order its
        // entries are in: one a SubIFD shares goes to this IFD's set.
        if let Some(queued) = self.stack.get_mut(mark..) {
            queued.sort_by_key(|task| !matches!(task.kind, IfdKind::SubIfd(_)));
        }
        self.thumbnail(&mut ifd, thumbnail);
        for tag in ifd.normalize() {
            self.diagnostics.push(
                Diagnostic::new(DiagnosticKind::DuplicateTag)
                    .in_ifd(kind)
                    .for_tag(tag),
            );
        }
        if let Some(next) = raw.next()
            && let Some(next_kind) = kind.next_in_chain()
        {
            self.stack.insert(
                mark,
                Task {
                    kind: next_kind,
                    parent: None,
                    offset: next,
                    depth,
                },
            );
        }
        self.ifds.insert(kind, ifd);
    }

    /// Checks that `task` may be read (depth, duplicates, cycles, the IFD
    /// limit) and parses its IFD, accounting for its entry table. `None`,
    /// reported, if it may not or cannot be.
    fn open(&mut self, task: Task) -> Option<RawIfd<'a>> {
        let Task {
            kind,
            offset,
            depth,
            ..
        } = task;
        let limits = self.options.limits;

        if depth > limits.max_depth {
            self.report_at(DiagnosticKind::LimitExceeded(Limit::Depth), kind, offset);
            return None;
        }
        if self.ifds.contains_key(&kind) {
            // Two pointers to the same IFD (a shared link) are fine; two
            // pointers to different IFDs of one kind are not.
            if self.visited.get(&offset) != Some(&kind) {
                self.report_at(DiagnosticKind::DuplicateIfd, kind, offset);
            }
            return None;
        }
        if let Some(&seen) = self.visited.get(&offset) {
            // An Exif, GPS or Interop IFD another image's set already
            // holds, shared with it: the model keeps it there.
            if seen == kind || seen.in_set_of(kind.owner()) != kind {
                self.report_at(DiagnosticKind::Cycle, kind, offset);
            }
            return None;
        }
        // Every IFD visited counts, one later found corrupt and dropped too.
        if self.visited.len() >= self.budget.ifds {
            self.diagnostics
                .push(Diagnostic::new(DiagnosticKind::LimitExceeded(Limit::Ifds)).in_ifd(kind));
            self.stopped = true;
            return None;
        }
        let raw = (offset >= Header::LEN as u32)
            .then(|| RawIfd::parse(self.reader, offset))
            .flatten();
        let Some(raw) = raw else {
            self.report_at(DiagnosticKind::InvalidIfdOffset, kind, offset);
            return None;
        };
        self.visited.insert(offset, kind);
        // The declared table, cut to the block: a truncated IFD covers its
        // partial last entry too.
        let table = table_len(u64::from(raw.declared_len()));
        self.layout
            .account(u64::from(offset)..u64::from(offset) + table);
        if raw.is_truncated() {
            self.report_at(DiagnosticKind::Truncated, kind, offset);
        }
        Some(raw)
    }

    /// Reads the entries of `raw` into `ifd`, setting the thumbnail
    /// references aside. `None` if the IFD turns out not to be one (an
    /// invalid first entry), in which case it is dropped.
    fn read_entries(
        &mut self,
        ifd: &mut Ifd,
        raw: &RawIfd<'a>,
        task: Task,
    ) -> Option<ThumbnailRefs> {
        let Task {
            kind,
            offset,
            depth,
            ..
        } = task;
        // **quirk** (as ExifTool): an invalid type in the first entry means
        // the offset does not point at a real IFD, except for Sony ILCE
        // models, whose IFDs can start with an empty entry. Found before any
        // room is taken for it.
        if raw
            .entries()
            .next()
            .is_some_and(|entry| entry.ty().is_none())
            && !self.is_sony_ilce()
        {
            self.report_at(DiagnosticKind::CorruptIfd, kind, offset);
            return None;
        }
        let limits = self.options.limits;
        let mut thumbnail = ThumbnailRefs::default();
        let mut previous: Option<u16> = None;
        let mut unsorted = false;

        // Room for every entry in one allocation, within the entry limit and
        // the budget left, charged up front.
        let affordable = self.budget.alloc.saturating_sub(self.allocated) / size_of::<Entry>();
        let reserved = usize::from(raw.len())
            .min(usize::from(limits.max_entries))
            .min(affordable);
        ifd.entries.reserve_exact(reserved);
        self.allocated = self.allocated.saturating_add(reserved * size_of::<Entry>());
        // Every record but padding is charged, whether it ends up an entry,
        // a duplicate or a thumbnail reference: the reserved room first.
        let mut charged = 0usize;
        let mut bad_entries = 0usize;
        for (index, entry) in raw.entries().enumerate() {
            if self.stopped {
                break;
            }
            // Type 0 anywhere else is zero padding, not data.
            if entry.ty().is_none() && entry.type_id == 0 {
                continue;
            }
            if index >= usize::from(limits.max_entries) {
                self.report_at(DiagnosticKind::LimitExceeded(Limit::Entries), kind, offset);
                break;
            }
            if charged >= reserved && !self.charge(size_of::<Entry>(), kind) {
                break;
            }
            charged = charged.saturating_add(1);
            unsorted |= previous.is_some_and(|p| p > entry.tag);
            previous = Some(entry.tag);
            if self.entry(ifd, &mut thumbnail, entry, depth) {
                bad_entries = bad_entries.saturating_add(1);
            }
            // **quirk** (as ExifTool): this many bad entries means the rest
            // of the IFD is garbage; keep what came before.
            if bad_entries > MAX_BAD_ENTRIES {
                self.report_at(DiagnosticKind::CorruptIfd, kind, offset);
                break;
            }
        }

        if unsorted {
            self.report_at(DiagnosticKind::UnsortedEntries, kind, offset);
        }
        Some(thumbnail)
    }

    /// Whether IFD0 says this is a Sony ILCE camera.
    fn is_sony_ilce(&self) -> bool {
        self.ifds
            .get(&IfdKind::Primary)
            .and_then(|ifd| ifd.entry(Tag::MODEL))
            .and_then(|entry| entry.value().text())
            .is_some_and(|model| model.starts_with("ILCE"))
    }

    /// Handles one raw entry: follows pointers, sets aside thumbnail
    /// references, and decodes and checks everything else. Returns whether
    /// the entry is bad: its type is unknown, its value cannot be read, or
    /// its pointer is invalid.
    fn entry(
        &mut self,
        ifd: &mut Ifd,
        thumbnail: &mut ThumbnailRefs,
        raw: RawEntry<'a>,
        depth: u8,
    ) -> bool {
        let kind = ifd.kind;
        let tag = Tag::new(ifd.namespace(), raw.tag);

        if let Some(info) = tag.info()
            && let Role::Pointer(target) = info.role()
        {
            return self.pointer(kind, tag, raw, target, depth);
        }

        let (value, span) = match self.decode(kind, tag, raw) {
            Ok(decoded) => decoded,
            Err(unread) => return matches!(unread, Unread::Bad),
        };
        // Only a value of an unknown type has no span.
        let bad = span.is_none();

        if kind == IfdKind::Thumbnail && self.options.load_thumbnail {
            let slot = match tag {
                Tag::JPEG_INTERCHANGE_FORMAT => Some(&mut thumbnail.offset),
                Tag::JPEG_INTERCHANGE_FORMAT_LENGTH => Some(&mut thumbnail.length),
                _ => None,
            };
            if let Some(slot) = slot {
                // As for any repeated tag, the first is used and the others
                // are kept as duplicates.
                if slot.is_some() {
                    self.report_tag(DiagnosticKind::DuplicateTag, kind, tag, None);
                    ifd.duplicates.push(Entry::new(tag, value));
                } else {
                    *slot = Some((u32::from_value(&value).ok(), Entry::new(tag, value)));
                }
                return bad;
            }
        }
        // OffsetSchema is layout (how far the MakerNote moved), kept apart
        // from content so the writer can keep it consistent.
        // The model never holds tags the writer computes. A malformed
        // OffsetSchema (not one SLONG) describes no valid move: it is
        // reported and dropped, like a broken pointer.
        if tag == Tag::OFFSET_SCHEMA {
            match i32::from_value(&value) {
                Ok(schema) => {
                    self.layout.offset_schemas.insert(kind.owner(), schema);
                }
                Err(_) => self.check(kind, tag, &value, raw.count),
            }
            return bad;
        }
        // Each IFD's first out-of-line MakerNote (the one a duplicate check
        // keeps) is a candidate; `choose_maker_notes` picks one per set after
        // the walk.
        if tag == Tag::MAKER_NOTE
            && !ifd.entries.iter().any(|e| e.tag == Tag::MAKER_NOTE)
            && let Some(span) = &span
            && let Ok(at) = u32::try_from(span.start)
            && let Ok(len) = u32::try_from(span.end - span.start)
            && len > 4
        {
            self.layout
                .maker_note_candidates
                .entry(kind)
                .or_insert(at..at.saturating_add(len));
        }
        self.check(kind, tag, &value, raw.count);
        let mut entry = Entry::new(tag, value);
        // In 64 bits: a value may end past 4 GiB in a large TIFF file.
        entry.at = span;
        ifd.entries.push(entry);
        bad
    }

    /// Decodes an entry's value, reporting why when it cannot. Returns the
    /// value and the range it was read from; a value of an unknown type is
    /// kept undecoded, with no range, and reported.
    fn decode(
        &mut self,
        kind: IfdKind,
        tag: Tag,
        raw: RawEntry<'a>,
    ) -> Result<(Value, Option<Range<u64>>), Unread> {
        let at = u64::from(raw.offset());
        let Some(ty) = raw.ty() else {
            let unknown = DiagnosticKind::UnknownType(raw.type_id);
            self.report_tag(unknown, kind, tag, Some(at));
            let value = Value::Unknown {
                type_id: raw.type_id,
                count: raw.count,
                field: raw.field,
            };
            return Ok((value, None));
        };
        let Ok(span) = raw.span() else {
            self.report_tag(DiagnosticKind::ValueTooLarge, kind, tag, Some(at));
            return Err(Unread::Bad);
        };
        let owner = Admitted::Entry {
            tag,
            at: raw.offset(),
        };
        let data = self.admit(kind, span.clone(), owner)?;
        let value = Value::decode(ty, data, self.reader.byte_order());
        Ok((value, Some(span)))
    }

    /// Reads the bytes in `span` for `owner`, in IFD `kind`, once they are
    /// known to fit: inside the block, within the metadata cap and within
    /// the allocation budget, in that order, so a stream reads only what
    /// fits. Every refusal is reported.
    fn admit(
        &mut self,
        kind: IfdKind,
        span: Range<u64>,
        owner: Admitted,
    ) -> Result<Cow<'a, [u8]>, Unread> {
        if self.reader.contains(&span) {
            let len = span.end - span.start;
            // One value is never bigger than a metadata block may be, however
            // large the file (and so the budget) is.
            let size = usize::try_from(len).unwrap_or(usize::MAX);
            if size > self.options.limits.max_metadata {
                let limit = DiagnosticKind::LimitExceeded(Limit::Metadata);
                match owner {
                    Admitted::Entry { tag, at } => {
                        self.report_tag(limit, kind, tag, Some(u64::from(at)));
                    }
                    Admitted::Thumbnail => {
                        self.diagnostics
                            .push(Diagnostic::new(limit).in_ifd(kind).at(span.start));
                    }
                }
                return Err(Unread::Limit);
            }
            // Out-of-line value data is rewritten from the model, so its
            // source range may be reused. The MakerNote is the exception, and
            // the thumbnail is accounted for once it is read.
            if let Admitted::Entry { tag, .. } = owner
                && len > 4
            {
                if tag == Tag::MAKER_NOTE {
                    self.layout.account_maker_note(span.clone());
                } else {
                    self.layout.account(span.clone());
                }
            }
            if !self.charge(size, kind) {
                return Err(Unread::Limit);
            }
            if let Some(data) = self.reader.get(span.clone()) {
                return Ok(data);
            }
        }
        match owner {
            Admitted::Entry { tag, .. } => {
                self.report_tag(DiagnosticKind::OutOfBounds, kind, tag, Some(span.start));
            }
            Admitted::Thumbnail => {
                self.diagnostics.push(
                    Diagnostic::new(DiagnosticKind::InvalidThumbnail)
                        .in_ifd(kind)
                        .at(span.start),
                );
            }
        }
        Err(Unread::Bad)
    }

    /// Reports spec deviations of a decoded value. The value is kept as is.
    fn check(&mut self, kind: IfdKind, tag: Tag, value: &Value, count: u32) {
        let diagnostic = |k| Diagnostic::new(k).in_ifd(kind).for_tag(tag);
        if let Value::Utf8(_) = value
            && value.text().is_none()
        {
            self.diagnostics
                .push(diagnostic(DiagnosticKind::InvalidUtf8));
        }
        if tag == Tag::LEARNING_OPT_OUT_IN
            && let Value::Undefined(bytes) = value
            && crate::value::LearningPolicy::check(bytes, self.reader.byte_order()).is_err()
        {
            self.diagnostics
                .push(diagnostic(DiagnosticKind::InvalidValue));
        }
        let Some(info) = tag.info() else {
            return;
        };
        if let Some(ty) = value.ty()
            && !info.types().contains(&ty)
        {
            self.diagnostics
                .push(diagnostic(DiagnosticKind::TypeMismatch { found: ty }));
        }
        if !info.count().allows(count) {
            self.diagnostics
                .push(diagnostic(DiagnosticKind::CountMismatch { found: count }));
        }
        // IFD0, IFD1 and SubIFDs share TIFF tags; only Exif IFDs are distinct.
        if tag.namespace() == Namespace::Main
            && (info.ifd() == IfdKind::EXIF) != matches!(kind, IfdKind::Exif(_))
        {
            // In the IFD's own set: a page's Exif tag belongs in its Exif
            // IFD, and an IFD0 tag in its Exif IFD in the page itself.
            let expected = match info.ifd() {
                IfdKind::Primary => kind.owner().kind(),
                home => home.in_set_of(kind.owner()),
            };
            self.diagnostics
                .push(diagnostic(DiagnosticKind::MisplacedTag { expected }));
        }
    }

    /// Follows a pointer tag. Pointers are structure, not entries. Returns
    /// whether the entry is bad, as [`Walker::entry`] does.
    fn pointer(
        &mut self,
        kind: IfdKind,
        tag: Tag,
        raw: RawEntry<'a>,
        target: IfdKind,
        depth: u8,
    ) -> bool {
        let value = match self.decode(kind, tag, raw) {
            Ok((value, _)) => value,
            Err(unread) => return matches!(unread, Unread::Bad),
        };
        // **quirk:** some writers store pointers as SHORT. The offsets are
        // read in place, never widened into a list of their own.
        let count = value.count();
        let Some(mut offsets) = value.unsigned_iter().filter(|_| count > 0) else {
            let at = Some(u64::from(raw.offset()));
            self.report_tag(DiagnosticKind::InvalidPointer, kind, tag, at);
            return true;
        };
        let depth = depth.saturating_add(1);
        if let IfdKind::SubIfd(_) = target {
            // Per parent, not per tag: the writer merges duplicate SubIFDs
            // tags into one, which must read back with the same children.
            let existing = self.sub_ifds.count(kind);
            let max = usize::from(self.options.limits.max_sub_ifds).saturating_sub(existing);
            if count > max {
                let limit = DiagnosticKind::LimitExceeded(Limit::SubIfds);
                self.report_tag(limit, kind, tag, None);
            }
            for offset in offsets.take(max) {
                let Some(number) = self.sub_ifds.assign(kind) else {
                    break;
                };
                self.stack.push(Task {
                    kind: IfdKind::SubIfd(number),
                    parent: Some(kind),
                    offset,
                    depth,
                });
            }
        } else {
            if count != 1 {
                let mismatch = DiagnosticKind::CountMismatch { found: raw.count };
                self.report_tag(mismatch, kind, tag, None);
            }
            if let Some(offset) = offsets.next() {
                // The IFD the pointer is in decides whose set the target
                // joins: IFD0's for one in IFD0 or its Exif, GPS or
                // Interop IFD, a page's or SubIFD's for one under it.
                // Within a set the parent is the canonical one, which the
                // writer uses; a pointer found elsewhere in the set (a
                // quirk: GPS in the Exif IFD, say) does not change that.
                let target = target.in_set_of(kind.owner());
                self.stack.push(Task {
                    kind: target,
                    parent: target.default_parent(),
                    offset,
                    depth,
                });
            }
        }
        false
    }

    /// Extracts the IFD1 JPEG thumbnail. If it cannot be extracted, the
    /// reference tags are kept as ordinary entries so nothing is lost. A JPEG
    /// whose bytes overlap the IFD's own strips or tiles is the page's image
    /// data (an old-style JPEG page), not a thumbnail: it is not extracted, as
    /// with [`load_thumbnail(false)`], and nothing is reported, charged or
    /// accounted for.
    ///
    /// [`load_thumbnail(false)`]: crate::ExifReader::load_thumbnail
    fn thumbnail(&mut self, ifd: &mut Ifd, refs: ThumbnailRefs) {
        let ThumbnailRefs { offset, length } = refs;
        if let (Some((Some(at), _)), Some((Some(len), _))) = (&offset, &length)
            && !ifd.image_data_overlaps(*at, *len)
            && self.extract_thumbnail(ifd.kind, *at, *len)
        {
            return;
        }
        ifd.entries.extend(offset.map(|(_, e)| e));
        ifd.entries.extend(length.map(|(_, e)| e));
    }

    /// Reads the thumbnail's `len` bytes at `at`. Returns whether it did;
    /// if not, the reference tags are kept, and why is reported (or was,
    /// for a budget already exhausted).
    fn extract_thumbnail(&mut self, kind: IfdKind, at: u32, len: u32) -> bool {
        let span = u64::from(at)..u64::from(at) + u64::from(len);
        let Ok(bytes) = self.admit(kind, span.clone(), Admitted::Thumbnail) else {
            return false;
        };
        self.thumbnail = Some(bytes.into_owned());
        self.layout.thumbnail_at = Some(at);
        self.layout.account(span);
        true
    }
}

/// The ranges of a block of `len` bytes nothing read covers: not the
/// header, nor what `free` (IFDs, values), `referenced` (strips, tiles, the
/// thumbnail) or `maker_notes` holds, each sorted and merged. The byte
/// after something that ends at an odd offset brings the next offset to a
/// word boundary: it is alignment padding, which writers routinely leave,
/// and is not counted, whatever follows it.
fn unreferenced(
    len: u32,
    free: &[Range<u32>],
    referenced: &[Range<u32>],
    maker_notes: &[Range<u32>],
) -> Vec<Range<u32>> {
    let block = Header::LEN as u32..len;
    let mut gaps = subtract(core::slice::from_ref(&block), free);
    gaps = subtract(&gaps, referenced);
    gaps = subtract(&gaps, maker_notes);
    for gap in &mut gaps {
        // A gap starts at an odd offset only after something that ended
        // there: the header ends at 8.
        if gap.start % 2 == 1 {
            gap.start += 1;
        }
    }
    gaps.retain(|gap| !gap.is_empty());
    gaps
}

/// `gap` cut to its first and last non-zero bytes; `None` if it is all
/// zeros, which hold nothing (the writer zeroes what it leaves out). At
/// most `budget` bytes are read, and it is charged for them: what is left
/// unread once it runs out, or cannot be read, is kept, as it cannot be
/// shown to be zeros.
fn nonzero(reader: View<'_>, gap: Range<u32>, budget: &mut usize) -> Option<Range<u32>> {
    /// How many bytes are read at a time.
    const CHUNK: u32 = 4096;
    let mut chunk = |start: u32, end: u32| {
        let len = usize::try_from(end - start).unwrap_or(usize::MAX);
        *budget = budget.checked_sub(len)?;
        reader.get(u64::from(start)..u64::from(end))
    };
    let mut first = None;
    let mut at = gap.start;
    while at < gap.end {
        let end = at.saturating_add(CHUNK).min(gap.end);
        let Some(bytes) = chunk(at, end) else {
            return Some(at..gap.end);
        };
        if let Some(i) = bytes.iter().position(|&b| b != 0) {
            first = Some(at + u32::try_from(i).unwrap_or(0));
            break;
        }
        at = end;
    }
    let first = first?;
    let mut end = gap.end;
    while end > first {
        let start = end.saturating_sub(CHUNK).max(first);
        let Some(bytes) = chunk(start, end) else {
            return Some(first..gap.end);
        };
        if let Some(i) = bytes.iter().rposition(|&b| b != 0) {
            return Some(first..start + u32::try_from(i).unwrap_or(0) + 1);
        }
        end = start;
    }
    Some(first..first + 1)
}

/// The IFD1 thumbnail reference tags, held back until the IFD is done.
#[derive(Default)]
struct ThumbnailRefs {
    offset: Option<(Option<u32>, Entry)>,
    length: Option<(Option<u32>, Entry)>,
}

#[cfg(test)]
mod tests;
