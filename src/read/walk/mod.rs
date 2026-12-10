//! The IFD walker: reads a TIFF block into an [`Exif`], following IFD
//! pointers with an explicit stack, a visited set and resource limits, so it
//! always terminates and memory stays linear in the input.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics, Limit};
use crate::exif::{Exif, SourceLayout};
use crate::ifd::{Entry, Ifd, IfdKind};
use crate::ranges::merge_ranges;
use crate::read::ExifReader;
use crate::tag::{Namespace, Role, Tag};
use crate::tiff::{DataError, Header, RawEntry, RawIfd, View};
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

/// The allocation budget: what the walk may decode, and what it has.
struct Budget {
    limit: usize,
    used: usize,
}

impl Budget {
    /// Charges `bytes` against the budget. Returns `false` once it is
    /// exhausted.
    fn charge(&mut self, bytes: usize) -> bool {
        self.used = self.used.saturating_add(bytes);
        self.used <= self.limit
    }
}

/// The SubIFD numbers handed out, in visit order, and where each hangs.
#[derive(Default)]
struct SubIfdSlots {
    /// The number the next SubIFD gets.
    next: u16,
    /// For each SubIFD number handed out: its parent and its index in the
    /// parent's `SubIFDs` list. Used to renumber SubIFDs canonically.
    slots: BTreeMap<u16, (IfdKind, u16)>,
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
        self.slots.insert(number, (parent, index));
        self.next = next;
        Some(number)
    }

    /// The parent of SubIFD `number`, and its index in the parent's list.
    fn slot(&self, number: u16) -> Option<(IfdKind, u16)> {
        self.slots.get(&number).copied()
    }
}

/// Where things sat in the source block, for the writer: the ranges the
/// model fully accounts for, the MakerNote, the thumbnail and the
/// `OffsetSchema`.
struct LayoutTracker {
    /// The block's length, as a TIFF offset (saturated at `u32::MAX`).
    len: u32,
    free: Vec<core::ops::Range<u32>>,
    /// Each IFD's first out-of-line MakerNote: `(offset, length)`.
    maker_note_candidates: BTreeMap<IfdKind, (u32, u32)>,
    offset_schema: Option<i32>,
    thumbnail_at: Option<u32>,
}

impl LayoutTracker {
    /// A tracker for a block of `len` bytes.
    fn new(len: usize) -> Self {
        Self {
            len: u32::try_from(len).unwrap_or(u32::MAX),
            free: Vec::new(),
            maker_note_candidates: BTreeMap::new(),
            offset_schema: None,
            thumbnail_at: None,
        }
    }

    /// Records a source range the model fully accounts for.
    fn account(&mut self, start: u32, len: u32) {
        let end = start.saturating_add(len);
        if start < end && end <= self.len {
            self.free.push(start..end);
        }
    }

    /// Renames the IFDs the MakerNote candidates sit in, after SubIFDs are
    /// renumbered.
    fn remap(&mut self, remap: impl Fn(IfdKind) -> IfdKind) {
        let candidates = core::mem::take(&mut self.maker_note_candidates);
        self.maker_note_candidates = candidates.into_iter().map(|(k, v)| (remap(k), v)).collect();
    }

    /// The layout of the source, with the MakerNote the writer anchors
    /// chosen among those in `ifds`.
    fn into_source_layout(self, ifds: &BTreeMap<IfdKind, Ifd>) -> SourceLayout {
        SourceLayout {
            len: self.len,
            maker_note: Self::choose_maker_note(&self.maker_note_candidates, ifds),
            free: merge_ranges(self.free),
            offset_schema: self.offset_schema,
            thumbnail: self.thumbnail_at,
            referenced: None,
        }
    }

    /// Picks the MakerNote the writer anchors: the Exif IFD's, else the one
    /// in the first IFD in canonical order. The choice depends only on the
    /// model, never on where IFDs sat in the file, so it survives a write.
    fn choose_maker_note(
        candidates: &BTreeMap<IfdKind, (u32, u32)>,
        ifds: &BTreeMap<IfdKind, Ifd>,
    ) -> Option<(IfdKind, core::ops::Range<u32>)> {
        let order = |kind: &IfdKind| {
            let inner = match *kind {
                IfdKind::Chain(n) | IfdKind::SubIfd(n) => n,
                _ => 0,
            };
            (u8::from(*kind != IfdKind::Exif), kind.read_order(), inner)
        };
        candidates
            .iter()
            .filter(|(kind, _)| ifds.contains_key(kind))
            .min_by_key(|(kind, _)| order(kind))
            .map(|(&kind, &(at, len))| (kind, at..at.saturating_add(len)))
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
    budget: Budget,
    /// Set once a limit stops the walk: the allocation budget runs out, or
    /// the IFD count reaches its limit.
    stopped: bool,
    sub_ifds: SubIfdSlots,
    thumbnail: Option<Vec<u8>>,
    layout: LayoutTracker,
}

impl<'a, 'o> Walker<'a, 'o> {
    pub(super) fn new(reader: View<'a>, options: &'o ExifReader) -> Self {
        Self {
            reader,
            options,
            diagnostics: Diagnostics::default(),
            visited: BTreeMap::new(),
            ifds: BTreeMap::new(),
            stack: Vec::new(),
            budget: Budget {
                limit: options.limits.alloc_budget(reader.len()),
                used: 0,
            },
            stopped: false,
            sub_ifds: SubIfdSlots::default(),
            thumbnail: None,
            layout: LayoutTracker::new(reader.len()),
        }
    }

    /// Whether `len` bytes at `at` lie within the block.
    fn in_bounds(&self, at: u32, len: u32) -> bool {
        u64::from(at).saturating_add(u64::from(len))
            <= u64::try_from(self.reader.len()).unwrap_or(u64::MAX)
    }

    pub(super) fn run(mut self, ifd0: u32) -> (Exif, Diagnostics) {
        self.stack.push(Task {
            kind: IfdKind::Primary,
            parent: None,
            offset: ifd0,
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
            count.saturating_mul(core::mem::size_of::<core::ops::Range<u32>>()),
            IfdKind::Primary,
        );
        let len = self.layout.len;
        let layout = self.layout.into_source_layout(&self.ifds);
        let mut exif = Exif {
            byte_order: self.reader.byte_order(),
            ifds: self.ifds.into_values().collect(),
            thumbnail: self.thumbnail,
            layout: Some(layout),
        };
        if track {
            let referenced = exif.referenced(len);
            if let Some(layout) = &mut exif.layout {
                layout.referenced = Some(referenced);
            }
        }
        (exif, self.diagnostics)
    }

    /// Renumbers SubIFDs densely, in tree order: by parent, then by index in
    /// the parent's `SubIFDs` list. Numbers no longer depend on file layout
    /// or on pointers that failed, so they survive a write and read back.
    fn renumber_sub_ifds(&mut self) {
        let path = |mut kind: IfdKind| {
            // Parents always got their number before their children, so this
            // walks strictly downwards; the bound is just a backstop.
            let mut path = Vec::new();
            for _ in 0..=u16::MAX {
                let IfdKind::SubIfd(n) = kind else {
                    let chain = if let IfdKind::Chain(n) = kind { n } else { 0 };
                    path.push((kind.read_order(), chain));
                    break;
                };
                let Some((parent, index)) = self.sub_ifds.slot(n) else {
                    break;
                };
                path.push((u8::MAX, index));
                kind = parent;
            }
            path.reverse();
            path
        };
        let mut subs: Vec<(Vec<(u8, u16)>, u16)> = self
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
        let remap = |kind: IfdKind| match kind {
            IfdKind::SubIfd(n) => renumbered.get(&n).map_or(kind, |&m| IfdKind::SubIfd(m)),
            other => other,
        };
        let ifds = core::mem::take(&mut self.ifds);
        for (kind, mut ifd) in ifds {
            let kind = remap(kind);
            ifd.kind = kind;
            ifd.parent = ifd.parent.map(remap);
            self.ifds.insert(kind, ifd);
        }
        // Everything else that names a SubIFD must follow.
        self.layout.remap(remap);
    }

    fn report(&mut self, diagnostic: Diagnostic) {
        self.diagnostics.push(diagnostic);
    }

    /// Reports `kind` in IFD `ifd`, at offset `at`.
    fn report_at(&mut self, kind: DiagnosticKind, ifd: IfdKind, at: u32) {
        self.report(Diagnostic::new(kind).in_ifd(ifd).at(at));
    }

    /// Charges `bytes` against the allocation budget. Once the budget is
    /// exhausted the walk stops.
    fn charge(&mut self, bytes: usize, kind: IfdKind) -> bool {
        if self.budget.charge(bytes) {
            return true;
        }
        if !self.stopped {
            self.stopped = true;
            self.report(Diagnostic::new(DiagnosticKind::LimitExceeded(Limit::Alloc)).in_ifd(kind));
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
        let Some(thumbnail) = self.read_entries(&mut ifd, &raw, task) else {
            return;
        };
        self.thumbnail(&mut ifd, thumbnail);
        for tag in ifd.normalize() {
            self.report(
                Diagnostic::new(DiagnosticKind::DuplicateTag)
                    .in_ifd(kind)
                    .for_tag(tag),
            );
        }
        if let Some(next) = raw.next()
            && let Some(next_kind) = kind.next_in_chain()
        {
            self.stack.push(Task {
                kind: next_kind,
                parent: None,
                offset: next,
                depth,
            });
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
        if self.visited.contains_key(&offset) {
            self.report_at(DiagnosticKind::Cycle, kind, offset);
            return None;
        }
        if self.ifds.len() >= usize::from(limits.max_ifds) {
            self.report(Diagnostic::new(DiagnosticKind::LimitExceeded(Limit::Ifds)).in_ifd(kind));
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
        let table = 2u32
            .saturating_add(12u32.saturating_mul(u32::from(raw.len())))
            .saturating_add(4);
        self.layout.account(offset, table);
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
        let limits = self.options.limits;
        let mut thumbnail = ThumbnailRefs::default();
        let mut previous: Option<u16> = None;
        let mut unsorted = false;

        let mut bad_entries = 0usize;
        for (index, entry) in raw.entries().enumerate() {
            if self.stopped {
                break;
            }
            if entry.ty().is_none() {
                // **quirk** (as ExifTool): an invalid type in the first entry
                // means the offset does not point at a real IFD, except for
                // Sony ILCE models, whose IFDs can start with an empty entry.
                if index == 0 && !self.is_sony_ilce() {
                    self.report_at(DiagnosticKind::CorruptIfd, kind, offset);
                    return None;
                }
                // Type 0 later on is zero padding, not data.
                if entry.type_id == 0 {
                    continue;
                }
            }
            if index >= usize::from(limits.max_entries) {
                self.report_at(DiagnosticKind::LimitExceeded(Limit::Entries), kind, offset);
                break;
            }
            if !self.charge(size_of::<Entry>(), kind) {
                break;
            }
            unsorted |= previous.is_some_and(|p| p > entry.tag);
            previous = Some(entry.tag);
            let before = self.diagnostics.len();
            self.entry(ifd, &mut thumbnail, entry, depth);
            if self
                .diagnostics
                .since(before)
                .iter()
                .any(|d| d.kind.is_bad_entry())
            {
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
    /// references, and decodes and checks everything else.
    fn entry(
        &mut self,
        ifd: &mut Ifd,
        thumbnail: &mut ThumbnailRefs,
        raw: RawEntry<'a>,
        depth: u8,
    ) {
        let kind = ifd.kind;
        let tag = Tag::new(ifd.namespace(), raw.tag);

        if let Some(info) = tag.info()
            && let Role::Pointer(target) = info.role()
        {
            self.pointer(kind, tag, raw, target, depth);
            return;
        }

        let Some(value) = self.decode(kind, tag, raw) else {
            return;
        };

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
                    self.report(
                        Diagnostic::new(DiagnosticKind::DuplicateTag)
                            .in_ifd(kind)
                            .for_tag(tag),
                    );
                    ifd.duplicates.push(Entry::new(tag, value));
                } else {
                    *slot = Some((u32::from_value(&value).ok(), Entry::new(tag, value)));
                }
                return;
            }
        }
        // OffsetSchema is layout (how far the MakerNote moved), kept apart
        // from content so the writer can keep it consistent.
        // The model never holds tags the writer computes. A malformed
        // OffsetSchema (not one SLONG) describes no valid move: it is
        // reported and dropped, like a broken pointer.
        if tag == Tag::OFFSET_SCHEMA {
            match i32::from_value(&value) {
                Ok(schema) => self.layout.offset_schema = Some(schema),
                Err(_) => self.check(kind, tag, &value, raw.count),
            }
            return;
        }
        // Each IFD's first out-of-line MakerNote (the one a duplicate check
        // keeps) is a candidate; `choose_maker_note` picks one after the walk.
        if tag == Tag::MAKER_NOTE
            && !ifd.entries.iter().any(|e| e.tag == Tag::MAKER_NOTE)
            && let Ok(len) = raw.byte_len()
            && len > 4
            && let Ok(at) = raw.data_offset()
        {
            self.layout
                .maker_note_candidates
                .entry(kind)
                .or_insert((at, len));
        }
        self.check(kind, tag, &value, raw.count);
        let mut entry = Entry::new(tag, value);
        let len = raw.byte_len().ok();
        let start = raw.data_offset().ok();
        // In 64 bits: a value may end past 4 GiB in a large TIFF file.
        entry.at = start
            .zip(len)
            .map(|(start, len)| u64::from(start)..u64::from(start) + u64::from(len));
        ifd.entries.push(entry);
    }

    /// Decodes an entry's value, reporting why when it cannot.
    fn decode(&mut self, kind: IfdKind, tag: Tag, raw: RawEntry<'a>) -> Option<Value> {
        let Some(ty) = raw.ty() else {
            self.report(
                Diagnostic::new(DiagnosticKind::UnknownType(raw.type_id))
                    .in_ifd(kind)
                    .for_tag(tag)
                    .at(raw.offset()),
            );
            return Some(Value::Unknown {
                type_id: raw.type_id,
                count: raw.count,
                field: raw.field,
            });
        };
        // Bounds and budget come first: from a stream, the bytes are only
        // read once they are known to fit.
        if let (Ok(len), Ok(at)) = (raw.byte_len(), raw.data_offset())
            && self.in_bounds(at, len)
        {
            // One value is never bigger than a metadata block may be, however
            // large the file (and so the budget) is.
            let size = usize::try_from(len).unwrap_or(usize::MAX);
            if size > self.options.limits.max_metadata {
                self.report(
                    Diagnostic::new(DiagnosticKind::LimitExceeded(Limit::Metadata))
                        .in_ifd(kind)
                        .for_tag(tag)
                        .at(raw.offset()),
                );
                return None;
            }
            // Out-of-line value data is rewritten from the model, so its
            // source range may be reused. The MakerNote is the exception.
            if tag != Tag::MAKER_NOTE && len > 4 {
                self.layout.account(at, len);
            }
            if !self.charge(size, kind) {
                return None;
            }
        }
        match raw.data() {
            Ok(data) => Some(Value::decode(ty, &data, self.reader.byte_order())),
            Err(DataError::OutOfBounds { offset }) => {
                self.report(
                    Diagnostic::new(DiagnosticKind::OutOfBounds)
                        .in_ifd(kind)
                        .for_tag(tag)
                        .at(offset),
                );
                None
            }
            Err(DataError::TooLarge | DataError::UnknownType(_)) => {
                self.report(
                    Diagnostic::new(DiagnosticKind::ValueTooLarge)
                        .in_ifd(kind)
                        .for_tag(tag)
                        .at(raw.offset()),
                );
                None
            }
        }
    }

    /// Reports spec deviations of a decoded value. The value is kept as is.
    fn check(&mut self, kind: IfdKind, tag: Tag, value: &Value, count: u32) {
        let diagnostic = |k| Diagnostic::new(k).in_ifd(kind).for_tag(tag);
        if let Value::Utf8(_) = value
            && value.text().is_none()
        {
            self.report(diagnostic(DiagnosticKind::InvalidUtf8));
        }
        if tag == Tag::LEARNING_OPT_OUT_IN
            && let Value::Undefined(bytes) = value
            && crate::value::LearningPolicy::check(bytes, self.reader.byte_order()).is_err()
        {
            self.report(diagnostic(DiagnosticKind::InvalidValue));
        }
        let Some(info) = tag.info() else {
            return;
        };
        if let Some(ty) = value.ty()
            && !info.types().contains(&ty)
        {
            self.report(diagnostic(DiagnosticKind::TypeMismatch { found: ty }));
        }
        if !info.count().allows(count) {
            self.report(diagnostic(DiagnosticKind::CountMismatch { found: count }));
        }
        // IFD0, IFD1 and SubIFDs share TIFF tags; only the Exif IFD is distinct.
        if tag.namespace() == Namespace::Main
            && (info.ifd() == IfdKind::Exif) != (kind == IfdKind::Exif)
        {
            self.report(diagnostic(DiagnosticKind::MisplacedTag {
                expected: info.ifd(),
            }));
        }
    }

    /// Follows a pointer tag. Pointers are structure, not entries.
    fn pointer(&mut self, kind: IfdKind, tag: Tag, raw: RawEntry<'a>, target: IfdKind, depth: u8) {
        let invalid = |at| {
            Diagnostic::new(DiagnosticKind::InvalidPointer)
                .in_ifd(kind)
                .for_tag(tag)
                .at(at)
        };
        let Some(value) = self.decode(kind, tag, raw) else {
            return;
        };
        // **quirk:** some writers store pointers as SHORT.
        let offsets: Vec<u32> = match Vec::<u32>::from_value(&value) {
            Ok(offsets) if !offsets.is_empty() => offsets,
            _ => {
                self.report(invalid(raw.offset()));
                return;
            }
        };
        let depth = depth.saturating_add(1);
        if let IfdKind::SubIfd(_) = target {
            // Per parent, not per tag: the writer merges duplicate SubIFDs
            // tags into one, which must read back with the same children.
            let existing = self.sub_ifds.count(kind);
            let max = usize::from(self.options.limits.max_sub_ifds).saturating_sub(existing);
            if offsets.len() > max {
                self.report(
                    Diagnostic::new(DiagnosticKind::LimitExceeded(Limit::SubIfds))
                        .in_ifd(kind)
                        .for_tag(tag),
                );
            }
            for offset in offsets.into_iter().take(max) {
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
            if offsets.len() != 1 {
                self.report(
                    Diagnostic::new(DiagnosticKind::CountMismatch { found: raw.count })
                        .in_ifd(kind)
                        .for_tag(tag),
                );
            }
            if let Some(&offset) = offsets.first() {
                // Exif, GPS and Interop IFDs have one canonical parent, which
                // the writer uses; a pointer found elsewhere (a quirk) does
                // not change that. Only SubIFDs hang off different IFDs.
                self.stack.push(Task {
                    kind: target,
                    parent: target.default_parent(),
                    offset,
                    depth,
                });
            }
        }
    }

    /// Extracts the IFD1 JPEG thumbnail. If it cannot be extracted, the
    /// reference tags are kept as ordinary entries so nothing is lost. A
    /// JPEG whose bytes overlap the IFD's own strips or tiles is the page's
    /// image data (an old-style JPEG page), not a thumbnail: it is not
    /// extracted, as with
    /// [`load_thumbnail(false)`](crate::ExifReader::load_thumbnail), and
    /// nothing is reported, charged or accounted for.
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
        // Bounds and budget first, so a stream reads only what fits.
        let in_bounds = self.in_bounds(at, len);
        let size = usize::try_from(len).unwrap_or(usize::MAX);
        if in_bounds && size > self.options.limits.max_metadata {
            // Bigger than any metadata block may be: keep the references.
            self.report_at(DiagnosticKind::LimitExceeded(Limit::Metadata), kind, at);
            return false;
        }
        if in_bounds && !self.charge(size, kind) {
            // Out of budget (already reported): keep the references.
            return false;
        }
        if in_bounds && let Some(bytes) = self.reader.bytes(at, len) {
            self.thumbnail = Some(bytes.into_owned());
            self.layout.thumbnail_at = Some(at);
            self.layout.account(at, len);
            return true;
        }
        self.report_at(DiagnosticKind::InvalidThumbnail, kind, at);
        false
    }
}

/// The IFD1 thumbnail reference tags, held back until the IFD is done.
#[derive(Default)]
struct ThumbnailRefs {
    offset: Option<(Option<u32>, Entry)>,
    length: Option<(Option<u32>, Entry)>,
}

#[cfg(test)]
mod tests;
