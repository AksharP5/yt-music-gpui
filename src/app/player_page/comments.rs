//! Comments UI. Only the song-details worker can perform its read continuations.

use super::*;
use crate::app::player_bar::hover_fill;
use crate::comments::MaybePosted;
use crate::comments::{
    AuthorBadge, Comment, CommentAction, CommentImage, CommentLink, Composer, Page, Sort, Thread,
    Vote,
};
use crate::input::{InputEvent, SearchInput};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Load {
    Initial,
    Sort(usize),
    More,
    Replies(usize),
}

/// What a comment box writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Target {
    Video,
    /// A reply to the comment at this entry.
    Reply(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Control {
    Sort,
    SortOption(usize),
    Compose,
    Author(usize),
    /// One of a comment's links, counted from its start.
    Link(usize, usize),
    Read(usize),
    Like(usize),
    Dislike(usize),
    Reply(usize),
    Write(Target),
    Cancel(Target),
    Post(Target),
    Toggle(usize),
    More,
    Replies(usize),
}

/// Room after a comment's text: the web list's 12 px scrollbar and its 4 px margin.
const COMMENT_END: f32 = 16.;
const REPLY_TOGGLE_TOP: f32 = 12.;
const COMMENT_IMAGE_BATCH_WINDOW: Duration = Duration::from_millis(20);

#[derive(Default)]
struct CommentAnimationPaint {
    timer_fired: Rc<Cell<bool>>,
    time: Cell<Option<Instant>>,
    next_frame: Cell<Option<Instant>>,
}

impl CommentAnimationPaint {
    fn sample_time(&self) -> (Instant, Instant) {
        let time = self.time.get().unwrap_or_else(Instant::now);
        self.time.set(Some(time));
        let through = if self.timer_fired.get() {
            time + COMMENT_IMAGE_BATCH_WINDOW
        } else {
            time
        };
        (time, through)
    }

    fn request(&self, deadline: Instant) {
        self.next_frame.set(Some(
            self.next_frame
                .get()
                .map_or(deadline, |old| old.min(deadline)),
        ));
    }

    fn schedule(&self, window: &mut Window, cx: &mut App) {
        self.timer_fired.set(false);
        let (Some(time), Some(deadline)) = (self.time.get(), self.next_frame.get()) else {
            return;
        };
        let delay_after_paint = deadline.saturating_duration_since(time);
        let timer =
            window.use_keyed_state(
                "comment-image-timer",
                cx,
                |_, _| None::<(Instant, Task<()>)>,
            );
        timer.update(cx, |timer, cx| {
            if timer.as_ref().is_some_and(|(due, _)| *due == deadline) {
                return;
            }
            let timer_fired = self.timer_fired.clone();
            *timer = Some((
                deadline,
                cx.spawn(async move |timer, cx| {
                    cx.background_executor().timer(delay_after_paint).await;
                    let _ = timer.update(cx, |timer, cx| {
                        *timer = None;
                        timer_fired.set(true);
                        cx.notify();
                    });
                }),
            ));
        });
    }
}

#[derive(Default)]
struct CommentImagePlayback {
    frame: usize,
    next: Option<Instant>,
}

impl CommentImagePlayback {
    fn frame_at(
        &mut self,
        image: &RenderImage,
        time: Instant,
        through: Instant,
    ) -> (usize, Instant) {
        self.frame %= image.frame_count();
        let start = match self.next {
            Some(deadline) if deadline > through => return (self.frame, deadline),
            Some(deadline) => {
                self.frame = (self.frame + 1) % image.frame_count();
                deadline.max(time)
            }
            None => time,
        };
        let delay = Duration::from(image.delay(self.frame)).max(Duration::from_millis(16));
        let next = start + delay;
        self.next = Some(next);
        (self.frame, next)
    }
}

fn comment_indent(depth: usize) -> f32 {
    if depth == 0 {
        0.
    } else {
        48. + (depth.saturating_sub(1).min(3) as f32 * 36.)
    }
}

struct Pending {
    id: u64,
    load: Load,
}

/// An open comment box. Its params came with this list, so it goes with the list when the
/// song or account changes.
struct Draft {
    input: Entity<SearchInput>,
    params: String,
    posting: bool,
    error: Option<String>,
    _events: Subscription,
}

struct Entry {
    thread: Thread,
    expanded: bool,
    long: bool,
    /// Widest unwrapped `\n`-separated line at 14px Roboto, cached across resizes.
    max_line_width: Option<f32>,
    replies_open: bool,
    replies: Vec<usize>,
    depth: usize,
    error: Option<String>,
}

impl Entry {
    fn has_replies(&self) -> bool {
        self.thread.replies.is_some() || !self.replies.is_empty()
    }

    /// Only the first lines of the text show, above "Read more".
    fn cut(&self) -> bool {
        self.long && !self.expanded
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// The count and sort button scroll away with the comments, as on the web.
    Header,
    Comment(usize),
    Replies(usize),
    Toggle(usize),
    More,
}

/// Conservative upper bound (px per char) for printable ASCII at 14px Roboto;
/// the widest ASCII glyph ('W') is under 14.5px.
const COMMENT_ASCII_MAX_CHAR_WIDTH: f32 = 16.;

fn diff_rows(
    old_rows: &[Row],
    new_rows: &[Row],
    dirty_row: impl Fn(Row) -> bool,
) -> Option<(std::ops::Range<usize>, usize)> {
    let mut prefix = 0;
    while prefix < old_rows.len()
        && prefix < new_rows.len()
        && old_rows[prefix] == new_rows[prefix]
        && !dirty_row(old_rows[prefix])
    {
        prefix += 1;
    }
    let mut old_end = old_rows.len();
    let mut new_end = new_rows.len();
    while old_end > prefix
        && new_end > prefix
        && old_rows[old_end - 1] == new_rows[new_end - 1]
        && !dirty_row(old_rows[old_end - 1])
    {
        old_end -= 1;
        new_end -= 1;
    }
    if prefix == old_end && prefix == new_end {
        return None;
    }
    Some((prefix..old_end, new_end - prefix))
}

fn draft_controls(row: usize, target: Target) -> [(usize, Control); 3] {
    [Control::Write, Control::Cancel, Control::Post].map(|control| (row, control(target)))
}

/// Like the web, a timestamp is a link only while the song it names plays.
fn shown_links<'a>(
    comment: &'a Comment,
    track: &'a str,
) -> impl Iterator<Item = &'a (std::ops::Range<usize>, CommentLink)> {
    comment.links.iter().filter(move |(_, link)| match link {
        CommentLink::Web(_) | CommentLink::YouTube(_) => true,
        CommentLink::Timestamp { video_id, .. } => video_id == track,
    })
}

fn prune_focus<V>(focus: &mut HashMap<Control, V>, controls: &[(usize, Control)]) {
    if focus.is_empty() {
        return;
    }
    let active: HashSet<Control> = controls.iter().map(|&(_, control)| control).collect();
    focus.retain(|control, _| {
        matches!(control, Control::Sort | Control::SortOption(_)) || active.contains(control)
    });
}

fn like_label(comment: &Comment) -> Option<String> {
    let count = if comment.vote == Vote::Like {
        &comment.likes_liked
    } else {
        &comment.likes
    };
    match count.as_str() {
        "" => None,
        _ if comment.toolbar.like.is_some() => Some(count.clone()),
        "1" => Some("1 like".into()),
        _ => Some(format!("{count} likes")),
    }
}

fn comment_text_width(panel: Pixels, depth: usize) -> Pixels {
    let avatar = if depth == 0 { 36. } else { 24. };
    (panel - px(comment_indent(depth) + avatar + 16. + COMMENT_END)).max(px(1.))
}

fn comment_is_long_without_shaping(text: &str, available: f32) -> Option<bool> {
    let mut hard_lines = 1usize;
    let mut max_line_bytes = 0usize;
    let mut current_bytes = 0usize;
    let mut printable_ascii = true;
    for &byte in text.as_bytes() {
        if byte == b'\n' {
            hard_lines += 1;
            if hard_lines > 4 {
                return Some(true);
            }
            max_line_bytes = max_line_bytes.max(current_bytes);
            current_bytes = 0;
        } else {
            if !(0x20..=0x7e).contains(&byte) {
                printable_ascii = false;
            }
            current_bytes += 1;
        }
    }
    max_line_bytes = max_line_bytes.max(current_bytes);
    // At most 4 Unicode scalar values can produce at most 4 wrapped lines at any width.
    if text.chars().take(5).count() <= 4 {
        return Some(false);
    }
    if printable_ascii && max_line_bytes as f32 * COMMENT_ASCII_MAX_CHAR_WIDTH <= available {
        return Some(false);
    }
    None
}

pub(super) struct State {
    // Rendered controls can receive input until the frame after entries are replaced.
    generation: Rc<()>,
    track: String,
    session: Option<Arc<Session>>,
    pending: Option<Pending>,
    loaded: bool,
    sorting: Option<usize>,
    count: String,
    composer: Option<Composer>,
    drafts: HashMap<Target, Draft>,
    sorts: Vec<Sort>,
    sort_bounds: Rc<Cell<Bounds<Pixels>>>,
    image_timer_fired: Rc<Cell<bool>>,
    image_count: usize,
    entries: Vec<Entry>,
    measured_width: Option<Pixels>,
    measured_count: usize,
    roots: Vec<usize>,
    continuation: Option<Continuation>,
    message: Option<String>,
    error: Option<String>,
    rows: Vec<Row>,
    list: ListState,
    reply_anchor: Option<(usize, Pixels)>,
    controls: Vec<(usize, Control)>,
    focus: HashMap<Control, FocusHandle>,
    revealing: Option<(Control, Rc<Cell<bool>>)>,
    #[cfg(test)]
    rendered: HashSet<usize>,
}

impl State {
    pub(super) fn new() -> Self {
        Self {
            generation: Rc::new(()),
            track: String::new(),
            session: None,
            pending: None,
            loaded: false,
            sorting: None,
            count: "Comments".into(),
            composer: None,
            drafts: HashMap::new(),
            sorts: Vec::new(),
            sort_bounds: Rc::new(Cell::new(Bounds::default())),
            image_timer_fired: Rc::new(Cell::new(false)),
            image_count: 0,
            entries: Vec::new(),
            measured_width: None,
            measured_count: 0,
            roots: Vec::new(),
            continuation: None,
            message: None,
            error: None,
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            reply_anchor: None,
            controls: Vec::new(),
            focus: HashMap::new(),
            revealing: None,
            #[cfg(test)]
            rendered: HashSet::new(),
        }
    }

    pub(super) fn pending_id(&self) -> Option<u64> {
        self.pending.as_ref().map(|pending| pending.id)
    }

    pub(super) fn drop_error(&mut self) {
        self.error = None;
    }

    pub(super) fn cancel(&mut self) -> bool {
        self.pending.take().is_some()
    }

    fn rebuild(&mut self, reset: bool) {
        self.rebuild_with(reset, false, |_| false);
    }

    fn rebuild_controls(&mut self) {
        self.controls.clear();
        for (row, item) in self.rows.iter().enumerate() {
            match *item {
                Row::Header => {
                    if !self.sorts.is_empty() {
                        self.controls.push((row, Control::Sort));
                    }
                    if self.drafts.contains_key(&Target::Video) {
                        self.controls.extend(draft_controls(row, Target::Video));
                    } else if self.composer.is_some() {
                        self.controls.push((row, Control::Compose));
                    }
                }
                Row::Comment(index) => {
                    let entry = &self.entries[index];
                    let comment = &entry.thread.comment;
                    let toolbar = &comment.toolbar;
                    if comment.channel.is_some() {
                        self.controls.push((row, Control::Author(index)));
                    }
                    if !entry.cut() {
                        let links = shown_links(comment, &self.track).count();
                        self.controls
                            .extend((0..links).map(|link| (row, Control::Link(index, link))));
                    }
                    if entry.long {
                        self.controls.push((row, Control::Read(index)));
                    }
                    if toolbar.like.is_some() {
                        self.controls.push((row, Control::Like(index)));
                    }
                    if toolbar.dislike.is_some() {
                        self.controls.push((row, Control::Dislike(index)));
                    }
                    if toolbar.reply.is_some() {
                        self.controls.push((row, Control::Reply(index)));
                    }
                    if self.drafts.contains_key(&Target::Reply(index)) {
                        self.controls
                            .extend(draft_controls(row, Target::Reply(index)));
                    }
                    if !entry.replies_open && entry.has_replies() {
                        self.controls.push((row, Control::Toggle(index)));
                    }
                }
                Row::More => self.controls.push((row, Control::More)),
                Row::Replies(parent) => {
                    if self.entries[parent].thread.replies.is_some() {
                        self.controls.push((row, Control::Replies(parent)));
                    }
                }
                Row::Toggle(index) => self.controls.push((row, Control::Toggle(index))),
            }
        }
        prune_focus(&mut self.focus, &self.controls);
    }

    /// The row a comment box sits in, once the list knows it.
    fn draft_row(&self, target: Target) -> Option<usize> {
        match target {
            Target::Video => Some(0),
            Target::Reply(index) => self.rows.iter().position(|row| *row == Row::Comment(index)),
        }
        .filter(|row| *row < self.list.item_count())
    }

    fn remeasure_draft(&self, target: Target) {
        if let Some(row) = self.draft_row(target) {
            self.list.remeasure_items(row..row + 1);
        }
    }

    /// Reply boxes belong to the comments they answer, which a new sort replaces.
    fn drop_reply_drafts(&mut self) {
        self.drafts.retain(|target, _| *target == Target::Video);
    }

    fn rebuild_with(&mut self, reset: bool, header_changed: bool, dirty_row: impl Fn(Row) -> bool) {
        let mut top = self.list.logical_scroll_top();
        let anchor = self.rows.get(top.item_ix).copied();
        let old_rows = std::mem::take(&mut self.rows);
        self.image_count = 0;
        self.rows.reserve(old_rows.len());
        self.rows.push(Row::Header);
        let mut pending = self
            .roots
            .iter()
            .rev()
            .map(|index| Row::Comment(*index))
            .collect::<Vec<_>>();
        while let Some(row) = pending.pop() {
            self.rows.push(row);
            if let Row::Comment(index) = row {
                let entry = &self.entries[index];
                self.image_count += usize::from(entry.thread.comment.image.is_some());
                if entry.replies_open {
                    if entry.has_replies() {
                        pending.push(Row::Toggle(index));
                    }
                    if entry.thread.replies.is_some()
                        || entry.error.is_some()
                        || entry.replies.is_empty()
                    {
                        pending.push(Row::Replies(index));
                    }
                    pending.extend(entry.replies.iter().rev().map(|reply| Row::Comment(*reply)));
                }
            }
        }
        if self.continuation.is_some() || self.sorting.is_some() {
            self.rows.push(Row::More);
        }
        let mut anchor_found = false;
        if let Some(Row::Comment(id)) = anchor
            && let Some(row) = self
                .rows
                .iter()
                .position(|item| matches!(item, Row::Comment(index) if *index == id))
        {
            top.item_ix = row;
            anchor_found = true;
        }
        self.rebuild_controls();
        if reset || self.list.item_count() != old_rows.len() {
            self.list.reset(self.rows.len());
            if reset {
                self.reply_anchor = None;
            } else {
                self.list.scroll_to(top);
            }
            return;
        }
        let mut spliced_header = false;
        if let Some((old_range, new_count)) = diff_rows(&old_rows, &self.rows, dirty_row) {
            spliced_header = old_range.start == 0;
            let old_top = self.list.logical_scroll_top();
            self.list.splice(old_range.clone(), new_count);
            if old_range.contains(&old_top.item_ix) && anchor_found {
                self.list.scroll_to(top);
            }
        }
        if header_changed && !spliced_header && !self.rows.is_empty() {
            let old_top = self.list.logical_scroll_top();
            self.list.splice(0..1, 1);
            if old_top.item_ix == 0 {
                self.list.scroll_to(old_top);
            }
        }
    }

    fn control_row(&self, control: Control) -> Option<usize> {
        self.controls
            .iter()
            .find_map(|&(row, item)| (item == control).then_some(row))
    }

    fn set_replies_open(&mut self, index: usize, open: bool) {
        let toggle = Control::Toggle(index);
        let previous = self
            .control_row(toggle)
            .and_then(|row| self.list.bounds_for_item(row));
        self.entries[index].replies_open = open;
        self.rebuild_with(
            false,
            false,
            |row| matches!(row, Row::Comment(comment) if comment == index),
        );
        if !open
            && let Some(bounds) = previous
            && let Some(row) = self.control_row(toggle)
        {
            self.reply_anchor = Some((index, bounds.top() + px(REPLY_TOGGLE_TOP)));
            self.list.scroll_to(ListOffset {
                item_ix: row,
                offset_in_item: px(0.),
            });
        }
    }

    /// Recompute only when the panel resizes or a page adds comments.
    fn measure(&mut self, width: Pixels, window: &Window) {
        self.measure_with(
            width,
            |line| {
                let run = TextRun {
                    len: line.len(),
                    font: roboto(),
                    ..Default::default()
                };
                f32::from(
                    window
                        .text_system()
                        .layout_line(line, px(14.), &[run], None)
                        .width,
                )
            },
            |text, available| {
                if reads_right_to_left(text) {
                    let style = sized_style(14., window);
                    let text = BrokenText::new(text.to_owned().into(), &style, available, window);
                    return Some(text.rows() > 4);
                }
                let run = TextRun {
                    len: text.len(),
                    font: roboto(),
                    ..Default::default()
                };
                match window.text_system().shape_text(
                    text.to_owned().into(),
                    px(14.),
                    &[run],
                    Some(available),
                    None,
                ) {
                    Ok(lines) => Some(
                        lines
                            .iter()
                            .map(|line| line.size(px(20.)).height)
                            .sum::<Pixels>()
                            > px(80.),
                    ),
                    Err(error) => {
                        eprintln!("Could not measure comment text: {error:#}");
                        None
                    }
                }
            },
        );
    }

    fn measure_with(
        &mut self,
        width: Pixels,
        mut measure_line_width: impl FnMut(&str) -> f32,
        mut measure_wrapped_long: impl FnMut(&str, Pixels) -> Option<bool>,
    ) {
        let width_reset = self.measured_width.is_none();
        let start = if self.measured_width == Some(width) {
            if self.measured_count == self.entries.len() {
                return;
            }
            self.measured_count.min(self.entries.len())
        } else {
            self.measured_width = Some(width);
            0
        };
        let mut changed_entries = HashSet::new();
        for (offset, entry) in self.entries[start..].iter_mut().enumerate() {
            if width_reset {
                entry.max_line_width = None;
            }
            let text = &entry.thread.comment.text;
            let available = comment_text_width(width, entry.depth);
            let available_px = f32::from(available);
            let long = if let Some(quick) = comment_is_long_without_shaping(text, available_px) {
                quick
            } else {
                let max_width = *entry.max_line_width.get_or_insert_with(|| {
                    text.split('\n')
                        .map(&mut measure_line_width)
                        .fold(0_f32, f32::max)
                });
                if max_width <= available_px {
                    false
                } else {
                    let Some(long) = measure_wrapped_long(text, available) else {
                        continue;
                    };
                    long
                }
            };
            if entry.long != long {
                entry.long = long;
                changed_entries.insert(start + offset);
            }
        }
        self.measured_count = self.entries.len();
        if !changed_entries.is_empty() {
            self.rebuild_controls();
            let list_count = self.list.item_count();
            for (row_ix, row) in self.rows.iter().enumerate() {
                if row_ix < list_count
                    && let Row::Comment(entry_ix) = *row
                    && changed_entries.contains(&entry_ix)
                {
                    let old_top = self.list.logical_scroll_top();
                    self.list.splice(row_ix..row_ix + 1, 1);
                    if old_top.item_ix == row_ix {
                        self.list.scroll_to(old_top);
                    }
                }
            }
        }
    }

    fn handle(&mut self, control: Control, cx: &App) -> FocusHandle {
        self.focus
            .entry(control)
            .or_insert_with(|| cx.focus_handle().tab_index(0).tab_stop(true))
            .clone()
    }

    fn focus_control(&mut self, control: Control, window: &mut Window, cx: &mut App) {
        let pending = Rc::new(Cell::new(true));
        self.revealing = Some((control, pending.clone()));
        window.focus(&self.handle(control, cx), cx);
        if let Some(row) = self.control_row(control) {
            if self.list.bounds_for_item(row).is_some() {
                self.list.scroll_to_reveal_item(row);
            } else {
                // ListState gives unmeasured rows zero height. Reveal by index first.
                self.list.scroll_to(ListOffset {
                    item_ix: row,
                    offset_in_item: px(0.),
                });
            }
        }
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |_, _| pending.set(false));
        });
    }

    fn reveal_pending(&self, window: &Window) -> bool {
        self.revealing.as_ref().is_some_and(|(control, pending)| {
            pending.get()
                && self
                    .focus
                    .get(control)
                    .is_some_and(|focus| focus.is_focused(window))
        })
    }

    fn load_error(&mut self, load: Load) -> &mut Option<String> {
        match load {
            Load::Replies(index) => &mut self.entries[index].error,
            _ => &mut self.error,
        }
    }

    fn complete(
        &mut self,
        event: song_text::Event,
        session: Option<&Arc<Session>>,
        track: Option<&str>,
    ) -> Option<bool> {
        if self.pending_id() != Some(event.id) {
            return None;
        }
        let pending = self.pending.take()?;
        if !same_session(self.session.as_ref(), session) || track != Some(self.track.as_str()) {
            return None;
        }
        match event.result {
            Ok(SongText::Comments(page)) => self.apply(*page, pending.load),
            Err(error) => *self.load_error(pending.load) = Some(error),
            Ok(_) => return None,
        }
        Some(event.session_rejected)
    }

    /// The list for a renewed session of the same account. It loads again, but the comment
    /// being written stays, since YouTube's params for it belong to the account.
    pub(super) fn renewed(&mut self, session: &Arc<Session>, cx: &App) -> Self {
        let mut state = Self::new();
        state.track = std::mem::take(&mut self.track);
        state.session = Some(session.clone());
        if let Some(mut draft) = self.drafts.remove(&Target::Video) {
            // Its answer went to the old session and will never arrive.
            if std::mem::take(&mut draft.posting) {
                draft.error = Some(MaybePosted.to_string());
            }
            state
                .focus
                .insert(Control::Write(Target::Video), draft.input.focus_handle(cx));
            state.drafts.insert(Target::Video, draft);
        }
        state
    }

    /// Shows a comment YouTube just posted: a new one first, a reply first under its parent.
    fn add_posted(&mut self, thread: Thread, target: Target) {
        match target {
            Target::Video => {
                let root = self.insert(thread, None);
                self.roots.insert(0, root);
                self.rebuild_with(false, true, |_| false);
            }
            Target::Reply(parent) => {
                let reply = self.insert(thread, Some(parent));
                self.entries[parent].replies.insert(0, reply);
                self.entries[parent].replies_open = true;
                self.rebuild_with(false, false, |row| row == Row::Comment(parent));
            }
        }
    }

    /// Every copy of the comment shows `vote`, while the list still belongs to `video_id`.
    fn set_vote(&mut self, video_id: &str, comment_id: &str, vote: Vote) {
        if self.track != video_id {
            return;
        }
        for entry in &mut self.entries {
            if entry.thread.comment.id == comment_id {
                entry.thread.comment.vote = vote;
            }
        }
    }

    fn insert(&mut self, mut thread: Thread, parent: Option<usize>) -> usize {
        let depth = parent.map_or(0, |parent| self.entries[parent].depth + 1);
        let children = std::mem::take(&mut thread.children);
        let index = self.entries.len();
        self.entries.push(Entry {
            thread,
            long: false,
            max_line_width: None,
            expanded: false,
            replies_open: false,
            replies: Vec::new(),
            depth,
            error: None,
        });
        for child in children {
            let reply = self.insert(child, Some(index));
            self.entries[index].replies.push(reply);
        }
        index
    }

    fn apply(&mut self, page: Page, load: Load) {
        let previous_count = self.entries.len();
        if let Load::Replies(index) = load {
            let mut existing: HashSet<String> = self.entries[index]
                .replies
                .iter()
                .map(|&reply| self.entries[reply].thread.comment.id.clone())
                .collect();
            for thread in page.comments {
                if existing.insert(thread.comment.id.clone()) {
                    let reply = self.insert(thread, Some(index));
                    self.entries[index].replies.push(reply);
                }
            }
            self.entries[index].thread.replies = page
                .continuation
                .filter(|_| self.entries.len() > previous_count);
            self.entries[index].thread.more_replies = page.continuation_button;
            self.entries[index].error = page.message;
            self.rebuild_with(
                false,
                false,
                |row| matches!(row, Row::Replies(parent) if parent == index),
            );
            return;
        }
        let previous_header = (
            self.count.clone(),
            self.message.clone(),
            !self.sorts.is_empty(),
            self.composer.is_some(),
        );
        if load == Load::Initial {
            self.generation = Rc::new(());
            self.drop_reply_drafts();
            self.entries.clear();
            self.measured_count = 0;
            self.roots.clear();
        }
        if let Some(count) = page.count {
            self.count = count;
        }
        if page.composer.is_some() {
            self.composer = page.composer;
        }
        if !page.sorts.is_empty() {
            self.sorts = page.sorts;
        }
        if let Load::Sort(selected) = load {
            self.sorting = None;
            for (index, sort) in self.sorts.iter_mut().enumerate() {
                sort.selected = index == selected;
            }
        }
        let mut existing: HashSet<String> = self
            .roots
            .iter()
            .map(|&root| self.entries[root].thread.comment.id.clone())
            .collect();
        for thread in page.comments {
            if existing.insert(thread.comment.id.clone()) {
                let root = self.insert(thread, None);
                self.roots.push(root);
            }
        }
        self.continuation = page
            .continuation
            .filter(|_| load != Load::More || self.entries.len() > previous_count);
        self.message = page.message;
        self.loaded = true;
        let reset = matches!(load, Load::Initial | Load::Sort(_));
        let header_changed = !reset
            && (previous_header.0 != self.count
                || previous_header.1 != self.message
                || previous_header.2 != !self.sorts.is_empty()
                || previous_header.3 != self.composer.is_some());
        self.rebuild_with(reset, header_changed, |row| matches!(row, Row::More));
    }
}

impl Music {
    #[cfg(test)]
    #[cfg(unix)]
    pub(in crate::app) fn seed_comments_for_render(&mut self) {
        let mut page = crate::comments::parse_page(
            &serde_json::from_str(include_str!("../../fixtures/comments/initial.json")).unwrap(),
            None,
        )
        .unwrap();
        page.continuation = None;
        for thread in &mut page.comments {
            thread.comment.avatar = None;
        }
        if let Some(composer) = &mut page.composer {
            composer.avatar = None;
        }
        self.player_page.comments = State::new();
        self.player_page.comments.track = self.library.queue.current().unwrap().id.clone();
        self.player_page.comments.apply(page, Load::Initial);
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(in crate::app) fn seed_open_thread_for_test(&mut self, nested: bool) -> (ListState, usize) {
        self.seed_comments_for_render();
        let state = &mut self.player_page.comments;
        let template = state.entries[1].thread.clone();
        let comment = |name: String| {
            let mut thread = template.clone();
            thread.comment.id = name.clone();
            thread.comment.author = format!("@{name}");
            thread
        };
        for index in 0..20 {
            let root = state.insert(comment(format!("listener{index}")), None);
            state.roots.push(root);
        }
        let mut parent = state.roots[6];
        if nested {
            let child = state.insert(comment("nested".into()), Some(parent));
            state.entries[parent].replies.push(child);
            state.entries[parent].replies_open = true;
            parent = child;
        }
        state.entries[parent].thread.comment.author = "@parent".into();
        state.entries[parent].thread.replies_label = "12 replies".into();
        state.entries[parent].replies_open = true;
        for index in 0..12 {
            let reply = state.insert(comment(format!("reply{index}")), Some(parent));
            state.entries[parent].replies.push(reply);
        }
        state.rebuild(true);
        let toggle = state.control_row(Control::Toggle(parent)).unwrap();
        state.list.scroll_to(ListOffset {
            item_ix: toggle - 4,
            offset_in_item: px(17.),
        });
        (state.list.clone(), toggle)
    }

    #[cfg(all(test, unix))]
    pub(in crate::app) fn focus_first_comment_reply_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<FocusHandle> {
        let state = &mut self.player_page.comments;
        let (_, control) = state
            .controls
            .iter()
            .find(|(_, control)| matches!(control, Control::Toggle(_)))
            .copied()?;
        state.focus_control(control, window, cx);
        Some(state.handle(control, cx))
    }

    pub(in crate::app) fn player_page_displays_artwork(&self, url: &str) -> bool {
        match self.player_page.tab {
            PlayerTab::UpNext => self
                .library
                .queue
                .iter()
                .chain(&self.autoplay_tracks)
                .any(|track| track.thumbnail.as_deref() == Some(url)),
            PlayerTab::Lyrics => false,
            PlayerTab::Comments => self.player_page.comments.entries.iter().any(|entry| {
                entry.thread.comment.avatar.as_deref() == Some(url)
                    || entry
                        .thread
                        .comment
                        .image
                        .as_ref()
                        .is_some_and(|image| image.url == url)
            }),
            PlayerTab::Related => self
                .player_page
                .related
                .as_ref()
                .and_then(|details| details.result.as_ref()?.as_ref().ok())
                .is_some_and(|content| {
                    matches!(
                        content,
                        SongText::Related(page) if window::page_contains_artwork(page, url)
                    )
                }),
        }
    }

    pub(in crate::app) fn comments_reveal_pending(&self, window: &Window) -> bool {
        self.player_open
            && self.player_page.tab == PlayerTab::Comments
            && self.player_page.comments.reveal_pending(window)
    }

    fn focused_comment_control(&self, window: &Window) -> Option<usize> {
        if !self.player_open || self.player_page.tab != PlayerTab::Comments {
            return None;
        }
        let state = &self.player_page.comments;
        state.controls.iter().position(|(_, control)| {
            state
                .focus
                .get(control)
                .is_some_and(|focus| focus.is_focused(window))
        })
    }

    pub(in crate::app) fn move_comments_focus(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(current) = self.focused_comment_control(window) else {
            return false;
        };
        let state = &mut self.player_page.comments;
        let next = if reverse {
            current.checked_sub(1)
        } else {
            current
                .checked_add(1)
                .filter(|next| *next < state.controls.len())
        };
        let Some((_, control)) = next.map(|next| state.controls[next]) else {
            return false;
        };
        state.focus_control(control, window, cx);
        self.content_view.update(cx, |_, cx| cx.notify());
        true
    }

    /// Only the comments near the scroll position are drawn, so Tab from outside can land on
    /// one just out of view. Start from the end it came from instead.
    pub(in crate::app) fn enter_comments_focus(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focused_comment_control(window).is_none() {
            return;
        }
        let state = &mut self.player_page.comments;
        let end = if reverse {
            state.controls.last()
        } else {
            state.controls.first()
        };
        if let Some((_, control)) = end.copied() {
            state.focus_control(control, window, cx);
            self.content_view.update(cx, |_, cx| cx.notify());
        }
    }

    /// Like or Dislike on a comment: guests go to sign-in, as on the web; an account's
    /// vote shows at once and goes back if YouTube does not confirm it.
    fn press_comment_vote(
        &mut self,
        index: usize,
        like: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &self.player_page.comments;
        let Some(entry) = state.entries.get(index) else {
            return;
        };
        let comment = &entry.thread.comment;
        let Some((action, vote)) = comment.toolbar.press(like, comment.vote) else {
            return;
        };
        let session = self.account.as_ref().map(|account| &account.session);
        match action {
            CommentAction::SignIn if session.is_none() => self.connect_account(window, cx),
            CommentAction::Send(token)
                if session.is_some() && same_session(state.session.as_ref(), session) =>
            {
                let video_id = state.track.clone();
                let comment_id = comment.id.clone();
                let mutation = Mutation::VoteComment {
                    video_id: video_id.clone(),
                    comment_id: comment_id.clone(),
                    action: token.clone(),
                    previous: comment.vote,
                };
                if self.mutate(mutation, cx) {
                    self.player_page
                        .comments
                        .set_vote(&video_id, &comment_id, vote);
                }
            }
            // The list belongs to another account and reloads for this one.
            _ => {}
        }
    }

    /// YouTube applies votes on one comment in the order they arrive. A refused vote
    /// takes its comment back to the vote it replaced and drops the ones queued after it.
    pub(in crate::app) fn comment_vote_applied(
        &mut self,
        mutation: Mutation,
        result: Result<Effect, String>,
        cx: &mut Context<Self>,
    ) {
        let key = mutation.key();
        let mut waiting = self.pending_mutations.remove(&key).unwrap_or_default();
        let Mutation::VoteComment {
            video_id,
            comment_id,
            previous,
            ..
        } = mutation
        else {
            return;
        };
        if let Err(error) = result {
            self.error = Some(error);
            self.player_page
                .comments
                .set_vote(&video_id, &comment_id, previous);
        } else if let Some(next) = waiting.pop_front() {
            let previous = match &next {
                Mutation::VoteComment { previous, .. } => *previous,
                _ => previous,
            };
            if self.mutate(next, cx) {
                self.pending_mutations.insert(key, waiting);
            } else {
                self.player_page
                    .comments
                    .set_vote(&video_id, &comment_id, previous);
            }
        }
        cx.notify();
    }

    /// The "Add a comment..." row or a Reply button: guests go to sign-in, an account gets
    /// a box to write in, with the params YouTube sent for it.
    fn open_comment_draft(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let state = &self.player_page.comments;
        if state.drafts.contains_key(&target) {
            return self
                .player_page
                .comments
                .focus_control(Control::Write(target), window, cx);
        }
        let (action, placeholder) = match target {
            Target::Video => match &state.composer {
                Some(composer) => (&composer.submit, composer.placeholder.clone()),
                None => return,
            },
            Target::Reply(index) => match state
                .entries
                .get(index)
                .and_then(|entry| entry.thread.comment.toolbar.reply.as_ref())
            {
                Some(action) => (action, "Add a reply...".into()),
                None => return,
            },
        };
        let session = self.account.as_ref().map(|account| &account.session);
        let params = match action {
            CommentAction::SignIn if session.is_none() => return self.connect_account(window, cx),
            CommentAction::Send(params)
                if session.is_some() && same_session(state.session.as_ref(), session) =>
            {
                params.clone()
            }
            // The list belongs to another account and reloads for this one.
            _ => return,
        };
        let input = cx.new(|cx| {
            let mut input = SearchInput::new(cx);
            input.set_multiline();
            input.set_placeholder(placeholder, cx);
            input.set_text_size(px(14.));
            input.set_line_height(px(20.));
            input.set_color(rgb(0xf1f1f1));
            input.set_placeholder_color(rgb(0xaaaaaa));
            input
        });
        let events = cx.subscribe_in(
            &input,
            window,
            move |view, _, event, window, cx| match event {
                InputEvent::Submit => view.post_comment(target, cx),
                InputEvent::Blur => view.close_comment_draft(target, window, cx),
                InputEvent::Changed => {
                    view.player_page.comments.remeasure_draft(target);
                    view.content_view.update(cx, |_, cx| cx.notify());
                }
            },
        );
        let state = &mut self.player_page.comments;
        state
            .focus
            .insert(Control::Write(target), input.focus_handle(cx));
        state.drafts.insert(
            target,
            Draft {
                input,
                params,
                posting: false,
                error: None,
                _events: events,
            },
        );
        state.rebuild_controls();
        state.remeasure_draft(target);
        state.focus_control(Control::Write(target), window, cx);
        self.content_view.update(cx, |_, cx| cx.notify());
    }

    /// Cancel or Escape. A box that is posting stays until YouTube answers.
    fn close_comment_draft(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let state = &mut self.player_page.comments;
        if state.drafts.get(&target).is_none_or(|draft| draft.posting) {
            return;
        }
        state.drafts.remove(&target);
        state.rebuild_controls();
        state.remeasure_draft(target);
        let opener = match target {
            Target::Video => Control::Compose,
            Target::Reply(index) => Control::Reply(index),
        };
        state.focus_control(opener, window, cx);
        self.content_view.update(cx, |_, cx| cx.notify());
    }

    /// Sends the draft once. Nothing sends it again: another try takes another press.
    fn post_comment(&mut self, target: Target, cx: &mut Context<Self>) {
        let state = &self.player_page.comments;
        let Some(draft) = state.drafts.get(&target) else {
            return;
        };
        let text = draft.input.read(cx).value().trim().to_owned();
        if text.is_empty() || draft.posting {
            return;
        }
        let parent = match target {
            Target::Video => None,
            Target::Reply(index) => Some(state.entries[index].thread.comment.id.clone()),
        };
        let mutation = Mutation::PostComment {
            video_id: state.track.clone(),
            params: draft.params.clone(),
            text,
            parent,
        };
        // A box reopened after a new sort must not queue behind the post still on its way.
        let waiting = self.pending_mutations.contains_key(&mutation.key());
        let sent = !waiting && self.mutate(mutation, cx);
        if let Some(draft) = self.player_page.comments.drafts.get_mut(&target) {
            draft.posting = sent;
            draft.error = if waiting {
                Some("Your last comment here is still being posted.".into())
            } else if sent {
                None
            } else {
                self.error.take()
            };
        }
        cx.notify();
    }

    /// YouTube's answer to a post. Only a comment YouTube returned goes in the list; on
    /// any failure the draft stays, with the reason.
    pub(in crate::app) fn comment_post_applied(
        &mut self,
        mutation: Mutation,
        result: Result<Effect, String>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.pending_mutations.remove(&mutation.key());
        let Mutation::PostComment {
            video_id, parent, ..
        } = mutation
        else {
            return;
        };
        let state = &mut self.player_page.comments;
        let sent_from = |target: &Target| match (target, &parent) {
            (Target::Video, None) => true,
            (Target::Reply(index), Some(parent)) => {
                state.entries[*index].thread.comment.id == *parent
            }
            _ => false,
        };
        let target = state
            .drafts
            .iter()
            .find(|(target, draft)| draft.posting && sent_from(target))
            .map(|(target, _)| *target)
            .filter(|_| state.track == video_id);
        let Some(target) = target else {
            // The box went with its list, so the toast is all that can say what happened.
            match result {
                Ok(_) => self.show_toast("Comment posted", cx),
                Err(error) => self.show_toast(error, cx),
            }
            return;
        };
        match result {
            Ok(Effect::CommentPosted(thread)) => {
                let had_focus = window.as_deref().is_some_and(|window| {
                    [Control::Write, Control::Cancel, Control::Post]
                        .iter()
                        .any(|control| {
                            state
                                .focus
                                .get(&control(target))
                                .is_some_and(|focus| focus.is_focused(window))
                        })
                });
                state.drafts.remove(&target);
                state.add_posted(*thread, target);
                if let Some(window) = window.filter(|_| had_focus) {
                    let opener = match target {
                        Target::Video => Control::Compose,
                        Target::Reply(index) => Control::Reply(index),
                    };
                    state.focus_control(opener, window, cx);
                }
            }
            result => {
                if let Some(draft) = state.drafts.get_mut(&target) {
                    draft.posting = false;
                    draft.error = Some(result.err().unwrap_or_else(|| MaybePosted.to_string()));
                }
                state.remeasure_draft(target);
            }
        }
        cx.notify();
    }

    pub(super) fn load_comments(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.library.queue.current() else {
            return;
        };
        let track = current.id.clone();
        let session = self.account.as_ref().map(|account| account.session.clone());
        let reset = {
            let state = &mut self.player_page.comments;
            if state.track != track || !same_session(state.session.as_ref(), session.as_ref()) {
                if state.cancel() {
                    self.player_page.worker.cancel();
                }
                *state = State::new();
                state.track = track;
                state.session = session;
                true
            } else {
                false
            }
        };
        if reset && matches!(self.overlay_kind(), Some(Overlay::CommentSort)) {
            // Its options belonged to the previous song; focus falls back to the page.
            self.drop_overlay(cx);
        }
        let state = &self.player_page.comments;
        if state.loaded || state.pending.is_some() || state.error.is_some() {
            return;
        }
        if let Some(token) = self
            .current_watch()
            .and_then(|watch| watch.comments.clone())
        {
            self.request_comments(Load::Initial, token);
        }
    }

    fn request_comments(&mut self, load: Load, token: Continuation) {
        let state = &mut self.player_page.comments;
        // Without its error, the row asks again once the pending load ends.
        *state.load_error(load) = None;
        if state.pending.is_some() {
            return;
        }
        if let Load::Sort(index) = load {
            state.generation = Rc::new(());
            state.drop_reply_drafts();
            state.sorting = Some(index);
            state.entries.clear();
            state.measured_count = 0;
            state.roots.clear();
            state.message = None;
            state.continuation = None;
            state.rebuild(true);
        }
        match self
            .player_page
            .worker
            .load(TextQuery::Comments(token), state.session.clone())
        {
            Ok(id) => {
                self.player_page.latest_request = id;
                state.pending = Some(Pending { id, load });
            }
            Err(error) => *state.load_error(load) = Some(format!("{error:#}")),
        }
    }

    pub(super) fn comments_loaded(&mut self, event: song_text::Event, cx: &mut Context<Self>) {
        let session = self.account.as_ref().map(|account| &account.session);
        let track = self.library.queue.current().map(|track| track.id.as_str());
        let Some(rejected) = self.player_page.comments.complete(event, session, track) else {
            return;
        };
        self.player_page.drop_unseen_errors();
        if rejected {
            self.refresh_session(false, cx);
        }
        cx.notify();
    }

    pub(super) fn comments_tab(
        &mut self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.player_page.comments.measure(px(width), window);
        let state = &self.player_page.comments;
        if !state.loaded {
            if let Some(error) = &state.error {
                return div()
                    .pt(px(16.))
                    .child(text!(pages::error_summary(error)))
                    .child(
                        div()
                            .id("retry-comments")
                            .role(Role::Button)
                            .aria_label("Retry")
                            .keyboard_control(self.theme)
                            .cursor_pointer()
                            .py(px(8.))
                            .child("Retry")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.player_page.comments.error = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element();
            }
            let message = if self
                .current_watch()
                .is_some_and(|watch| watch.comments.is_none())
            {
                "Comments are turned off"
            } else if state.pending.is_some() || self.track_details_pending() {
                "Loading…"
            } else {
                "Comments are unavailable"
            };
            return related_message(message.into(), self.theme);
        }
        let sorts = state
            .sorts
            .iter()
            .enumerate()
            .map(|(index, sort)| {
                (
                    index,
                    sort.label.clone(),
                    sort.selected,
                    sort.subtitle.clone(),
                )
            })
            .collect::<Vec<_>>();
        let rows = state.list.clone();
        let mut menu = matches!(self.overlay_kind(), Some(Overlay::CommentSort));
        if menu && rows.logical_scroll_top().item_ix > 0 {
            menu = false;
            cx.defer_in(window, |view, window, cx| {
                if let Some(overlay) = &mut view.overlay
                    && matches!(overlay.kind, Overlay::CommentSort)
                {
                    overlay.opener = None;
                    view.close_overlay(window, cx);
                }
            });
        }
        if !menu {
            self.clear_video_cover_slot(VideoCoverSlot::CommentSort, window);
        }
        let sort_bounds = state.sort_bounds.clone();
        let timer_fired = state.image_timer_fired.clone();
        self.scroll_areas.page = Some(Scroller::List(rows.clone()));
        let option_focus = sorts
            .iter()
            .map(|(index, _, _, _)| {
                self.player_page
                    .comments
                    .handle(Control::SortOption(*index), cx)
            })
            .collect::<Vec<_>>();
        let animation = Rc::new(CommentAnimationPaint {
            timer_fired,
            ..Default::default()
        });
        let image_animation = animation.clone();
        div()
            .relative()
            .id("comments-tab")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .when(menu, |body| {
                let trigger = sort_bounds.get();
                let menu_width = px(295.);
                let margin = px(8.);
                let menu_padding = px(8.);
                let row_height = px(72.);
                let menu_height = row_height * sorts.len() as f32 + menu_padding * 2.;
                let viewport = window.viewport_size();
                let below = trigger.bottom() + px(10.);
                let above = trigger.top() - px(24.);
                let dropdown_clearance = px(10.);
                let open_above = below + menu_height + dropdown_clearance > viewport.height
                    && above >= menu_height + margin;
                let open_right = trigger.left() + menu_width + margin <= viewport.width;
                let (anchor, position) = match (open_above, open_right) {
                    (false, true) => (Anchor::TopLeft, point(trigger.left(), below)),
                    (false, false) => (Anchor::TopRight, point(trigger.right(), below)),
                    (true, true) => (Anchor::BottomLeft, point(trigger.left(), above)),
                    (true, false) => (Anchor::BottomRight, point(trigger.right(), above)),
                };
                body.child(
                    deferred(
                        anchored()
                            .anchor(anchor)
                            .position(position)
                            .snap_to_window_with_margin(margin)
                            .child(
                                div()
                                    .id("comments-sort-menu")
                                    .relative()
                                    .role(Role::Menu)
                                    .aria_label("Sort comments")
                                    .track_focus(&self.overlay_focus)
                                    .tab_group()
                                    .tab_stop(false)
                                    .w(menu_width)
                                    .py(menu_padding)
                                    .rounded(px(12.))
                                    .bg(rgb(0x282828))
                                    .shadow_lg()
                                    .occlude()
                                    .child(Self::video_cover_slot_canvas(
                                        VideoCoverSlot::CommentSort,
                                        cx.weak_entity(),
                                    ))
                                    .children(sorts.into_iter().map(
                                        |(index, label, selected, subtitle)| {
                                            div()
                                                .id(("comment-sort-option", index))
                                                .role(Role::MenuItemRadio)
                                                .aria_label(label.clone())
                                                .aria_toggled(selected.into())
                                                .track_focus(&option_focus[index])
                                                .cursor_pointer()
                                                .min_h(row_height)
                                                .px(px(16.))
                                                .flex()
                                                .flex_col()
                                                .justify_center()
                                                .text_size(px(14.))
                                                .line_height(px(20.))
                                                .text_color(rgb(0xf1f1f1))
                                                .bg(if selected {
                                                    rgb(0x3d3d3d)
                                                } else {
                                                    rgb(0x282828)
                                                })
                                                .focus(|style| {
                                                    style.bg(rgb(if selected {
                                                        0x525252
                                                    } else {
                                                        0x404040
                                                    }))
                                                })
                                                .hover(|style| style.bg(rgb(0x3e3e3e)))
                                                .child(label)
                                                .when_some(subtitle, |row, subtitle| {
                                                    row.child(
                                                        div()
                                                            .whitespace_normal()
                                                            .text_size(px(12.))
                                                            .line_height(px(18.))
                                                            .text_color(rgb(0xaaaaaa))
                                                            .child(subtitle),
                                                    )
                                                })
                                                .on_click(cx.listener(
                                                    move |view, _, window, cx| {
                                                        view.close_overlay(window, cx);
                                                        if let Some(sort) = view
                                                            .player_page
                                                            .comments
                                                            .sorts
                                                            .get(index)
                                                        {
                                                            let token = sort.continuation.clone();
                                                            if view.player_page.comments.cancel() {
                                                                view.player_page.worker.cancel();
                                                            }
                                                            view.request_comments(
                                                                Load::Sort(index),
                                                                token,
                                                            );
                                                        }
                                                        cx.notify();
                                                    },
                                                ))
                                        },
                                    ))
                                    .on_mouse_down_out(cx.listener(
                                        |view, event: &MouseDownEvent, window, cx| {
                                            if !view
                                                .player_page
                                                .comments
                                                .sort_bounds
                                                .get()
                                                .contains(&event.position)
                                            {
                                                view.close_overlay(window, cx);
                                            }
                                        },
                                    )),
                            ),
                    )
                    .with_priority(1),
                )
            })
            .child(
                list(
                    rows,
                    cx.processor(move |view, index, window, cx| {
                        view.comment_list_row(index, &image_animation, window, cx)
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, (), window, cx| animation.schedule(window, cx),
                )
                .absolute()
                .size_0(),
            )
            .into_any_element()
    }

    /// The first row holds the count, sort button and any message in place of comments.
    fn comments_header(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.player_page.comments;
        let compact = state.measured_width.is_some_and(|width| width < px(288.));
        let count = state.count.clone();
        let sortable = !state.sorts.is_empty();
        let measured_sort = state.sort_bounds.clone();
        let message = state.message.clone().or_else(|| {
            (state.entries.is_empty() && state.sorting.is_none()).then(|| "No comments yet".into())
        });
        let composer = state
            .composer
            .clone()
            .filter(|_| !state.drafts.contains_key(&Target::Video));
        let sort_focus = self.player_page.comments.handle(Control::Sort, cx);
        let composer = match composer {
            Some(composer) => Some(self.comment_composer(composer, cx)),
            None => self
                .comment_editor(Target::Video, window, cx)
                .map(|editor| {
                    div()
                        .mb(px(32.))
                        .mr(px(COMMENT_END))
                        .child(editor)
                        .into_any_element()
                }),
        };
        div()
            .child(
                div()
                    .pt(px(24.))
                    .pb(px(if composer.is_some() { 24. } else { 32. }))
                    .flex()
                    .items_center()
                    .pr(px(COMMENT_END))
                    .gap(px(if compact { 12. } else { 32. }))
                    .child(
                        div()
                            .min_w_0()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xf1f1f1))
                            .text_size(px(if compact { 18. } else { 20. }))
                            .line_height(px(28.))
                            .child(count),
                    )
                    .when(sortable, |header| {
                        let owner = matches!(self.overlay_kind(), Some(Overlay::CommentSort))
                            .then(|| cx.weak_entity());
                        header.child(
                            div()
                                .id("comment-sort")
                                .role(Role::Button)
                                .aria_label("Sort comments")
                                .track_focus(&sort_focus)
                                .keyboard_control(self.theme)
                                .cursor_pointer()
                                .relative()
                                .top(px(-2.))
                                .child(
                                    canvas(
                                        move |bounds, window, cx| {
                                            measured_sort.set(bounds);
                                            if let Some(owner) = &owner
                                                && !window.content_mask().bounds.intersects(&bounds)
                                            {
                                                let owner = owner.clone();
                                                window.defer(cx, move |window, cx| {
                                                    let _ = owner.update(cx, |view, cx| {
                                                        if let Some(overlay) = &mut view.overlay
                                                            && matches!(
                                                                overlay.kind,
                                                                Overlay::CommentSort
                                                            )
                                                        {
                                                            overlay.opener = None;
                                                            view.close_overlay(window, cx);
                                                        }
                                                    });
                                                });
                                            }
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0(),
                                )
                                .size(px(24.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon("sort", 24., rgb(0xf1f1f1).into()).flex_shrink_0())
                                .on_click(cx.listener(|view, _, window, cx| {
                                    if matches!(view.overlay_kind(), Some(Overlay::CommentSort)) {
                                        view.close_overlay(window, cx);
                                    } else {
                                        view.open_overlay(Overlay::CommentSort, window, cx);
                                        let state = &mut view.player_page.comments;
                                        let selected = state
                                            .sorts
                                            .iter()
                                            .position(|sort| sort.selected)
                                            .unwrap_or_default();
                                        window.focus(
                                            &state.handle(Control::SortOption(selected), cx),
                                            cx,
                                        );
                                    }
                                })),
                        )
                    }),
            )
            .children(composer)
            .when_some(message, |header, message| {
                header.child(
                    div()
                        .py(px(16.))
                        .text_size(px(14.))
                        .text_color(self.theme.muted)
                        .child(text!(message)),
                )
            })
            .into_any_element()
    }

    /// The web's "Add a comment..." row. A guest's opens sign-in, an account's a box.
    fn comment_composer(&mut self, composer: Composer, cx: &mut Context<Self>) -> AnyElement {
        let focus = self.player_page.comments.handle(Control::Compose, cx);
        let avatar = self.art(composer.avatar.as_deref(), 24., ArtworkShape::Circle);
        let open = |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            view.open_comment_draft(Target::Video, window, cx)
        };
        div()
            .id("comment-composer")
            .role(Role::Button)
            .aria_label(composer.placeholder.clone())
            .track_focus(&focus)
            .keyboard_control(self.theme)
            .cursor_text()
            .mb(px(32.))
            .mr(px(COMMENT_END))
            .flex()
            .gap(px(12.))
            .child(avatar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pb(px(4.))
                    .border_b_1()
                    .border_color(gpui::white().opacity(0.2))
                    .text_size(px(14.))
                    .line_height(px(20.))
                    .text_color(rgb(0xaaaaaa))
                    .child(composer.placeholder),
            )
            .on_click(cx.listener(move |view, _, window, cx| open(view, window, cx)))
            .on_a11y_action(AccessibleAction::Click, assistive_press(cx, open))
            .into_any_element()
    }

    /// An open box: the account's avatar, the text above a line, then Cancel and Comment
    /// (Reply for a reply), which stays off while the text is empty or posting.
    fn comment_editor(
        &mut self,
        target: Target,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = &mut self.player_page.comments;
        let draft = state.drafts.get(&target)?;
        let input = draft.input.clone();
        let posting = draft.posting;
        let error = draft.error.clone();
        let ready = !posting && !input.read(cx).value().trim().is_empty();
        let focused = input.focus_handle(cx).is_focused(window);
        let avatar = state
            .composer
            .as_ref()
            .and_then(|composer| composer.avatar.clone());
        let cancel_focus = state.handle(Control::Cancel(target), cx);
        let post_focus = state.handle(Control::Post(target), cx);
        let generation = state.generation.clone();
        let avatar = self.art(avatar.as_deref(), 24., ArtworkShape::Circle);
        let theme = self.theme;
        let slot = match target {
            Target::Video => 0,
            Target::Reply(index) => index + 1,
        };
        let current = move |view: &Self| {
            target == Target::Video
                || Rc::ptr_eq(&view.player_page.comments.generation, &generation)
        };
        let cancel = {
            let current = current.clone();
            move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                if current(view) {
                    view.close_comment_draft(target, window, cx);
                }
            }
        };
        let post = move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            if current(view) {
                view.post_comment(target, cx);
            }
        };
        let pill = |id: &'static str, label: &'static str, focus: &FocusHandle| {
            div()
                .id((id, slot))
                .role(Role::Button)
                .aria_label(label)
                .track_focus(focus)
                .keyboard_control(theme)
                .h(px(36.))
                .px(px(16.))
                .flex()
                .items_center()
                .rounded_full()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .child(label)
        };
        let submit_label = match target {
            Target::Video => "Comment",
            Target::Reply(_) => "Reply",
        };
        Some(
            div()
                .flex()
                .gap(px(12.))
                .child(avatar)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .pb(px(4.))
                                .border_b_1()
                                .border_color(if focused {
                                    rgb(0xf1f1f1).into()
                                } else {
                                    gpui::white().opacity(0.2)
                                })
                                .child(input),
                        )
                        .when_some(error, |editor, error| {
                            editor.child(
                                div()
                                    .id(("comment-error", slot))
                                    .role(Role::Alert)
                                    .aria_label(error.clone())
                                    .announced(Live::Assertive)
                                    .mt(px(8.))
                                    .text_size(px(12.))
                                    .line_height(px(18.))
                                    .text_color(rgb(0xf1a6ae))
                                    .child(error),
                            )
                        })
                        .child(
                            div()
                                .mt(px(8.))
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .child(
                                    pill("comment-cancel", "Cancel", &cancel_focus)
                                        .text_color(if posting {
                                            rgb(0x717171)
                                        } else {
                                            rgb(0xf1f1f1)
                                        })
                                        .when(!posting, |button| {
                                            button
                                                .cursor_pointer()
                                                .hover(|style| style.bg(gpui::white().opacity(0.1)))
                                        })
                                        .on_click(cx.listener({
                                            let cancel = cancel.clone();
                                            move |view, _, window, cx| cancel(view, window, cx)
                                        }))
                                        .on_a11y_action(
                                            AccessibleAction::Click,
                                            assistive_press(cx, cancel),
                                        ),
                                )
                                .child(
                                    pill("comment-post", submit_label, &post_focus)
                                        .map(|button| {
                                            if ready {
                                                button
                                                    .bg(rgb(0x3ea6ff))
                                                    .text_color(rgb(0x0f0f0f))
                                                    .cursor_pointer()
                                                    .hover(|style| style.bg(rgb(0x65b8ff)))
                                            } else {
                                                button
                                                    .bg(gpui::white().opacity(0.1))
                                                    .text_color(rgb(0x717171))
                                            }
                                        })
                                        .on_click(cx.listener({
                                            let post = post.clone();
                                            move |view, _, window, cx| post(view, window, cx)
                                        }))
                                        .on_a11y_action(
                                            AccessibleAction::Click,
                                            assistive_press(cx, post),
                                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn comment_list_row(
        &mut self,
        index: usize,
        animation: &Rc<CommentAnimationPaint>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        #[cfg(test)]
        self.player_page.comments.rendered.insert(index);
        let Some(row) = self.player_page.comments.rows.get(index).copied() else {
            return div().into_any_element();
        };
        match row {
            Row::Header => self.comments_header(window, cx),
            Row::Comment(index) => self.comment_row(index, animation, window, cx),
            Row::Toggle(index) => {
                let indent = comment_indent(self.player_page.comments.entries[index].depth);
                div()
                    .relative()
                    .h(px(72.))
                    .pl(px(indent + if indent == 0. { 52. } else { 40. }))
                    .pt(px(REPLY_TOGGLE_TOP))
                    .pb(px(24.))
                    .flex()
                    .children(self.comment_guides(row))
                    .child(self.comment_reply_toggle(index, cx))
                    .into_any_element()
            }
            Row::More | Row::Replies(_) => {
                let state = &self.player_page.comments;
                let generation = state.generation.clone();
                let parent = match row {
                    Row::Replies(parent) => Some(parent),
                    _ => None,
                };
                let (load, token, error) = if let Some(parent) = parent {
                    let entry = &state.entries[parent];
                    (
                        Load::Replies(parent),
                        entry.thread.replies.clone(),
                        entry.error.clone(),
                    )
                } else if let Some(index) = state.sorting {
                    (
                        Load::Sort(index),
                        Some(state.sorts[index].continuation.clone()),
                        state.error.clone(),
                    )
                } else {
                    (Load::More, state.continuation.clone(), state.error.clone())
                };
                let row = div()
                    .relative()
                    .when_some(parent, |body, parent| {
                        let depth = state.entries[parent].depth;
                        body.pl(px(
                            comment_indent(depth) + if depth == 0 { 52. } else { 40. }
                        ))
                    })
                    .children(self.comment_guides(row))
                    .text_size(px(13.))
                    .text_color(self.theme.muted);
                let Some(token) = token else {
                    return row
                        .py(px(16.))
                        .child(text!(
                            id = ("comments-end", index),
                            error.unwrap_or_else(|| "No replies".into())
                        ))
                        .into_any_element();
                };
                let button = parent.and_then(|index| {
                    let entry = &state.entries[index];
                    entry
                        .thread
                        .more_replies
                        .clone()
                        .filter(|_| !entry.replies.is_empty())
                });
                if button.is_none() && error.is_none() && state.pending.is_none() {
                    // Queue after layout; the list's measurement pass must not perform IO.
                    let token = token.clone();
                    let view = cx.weak_entity();
                    let generation = generation.clone();
                    cx.defer(move |cx| {
                        let _ = view.update(cx, |view, cx| {
                            if view.player_open
                                && view.player_page.tab == PlayerTab::Comments
                                && Rc::ptr_eq(&view.player_page.comments.generation, &generation)
                            {
                                view.request_comments(load, token);
                                cx.notify();
                            }
                        });
                    });
                }
                let show_more = button.filter(|_| error.is_none());
                let control = parent.map_or(Control::More, Control::Replies);
                let focus = self.player_page.comments.handle(control, cx);
                let click = cx.listener(move |view, _, _, cx| {
                    let state = &mut view.player_page.comments;
                    if Rc::ptr_eq(&state.generation, &generation) {
                        if let Some(parent) = parent {
                            state.entries[parent].thread.more_replies = None;
                        }
                        view.request_comments(load, token.clone());
                        cx.notify();
                    }
                });
                if let Some(label) = show_more {
                    let label = if label.is_empty() {
                        "Show more replies".into()
                    } else {
                        label
                    };
                    return row
                        .flex()
                        .pt(px(REPLY_TOGGLE_TOP))
                        .child(
                            self.comment_reply_button(
                                ("comments-more", index),
                                &focus,
                                label,
                                false,
                            )
                            .on_click(click),
                        )
                        .into_any_element();
                }
                let status: SharedString = error
                    .as_ref()
                    .map(|error| format!("{}  Retry", pages::error_summary(error)))
                    .unwrap_or_else(|| "Loading…".into())
                    .into();
                row.id(("comments-more", index))
                    .role(Role::Button)
                    .aria_label(status.clone())
                    .track_focus(&focus)
                    .keyboard_control(self.theme)
                    .cursor_pointer()
                    .py(px(16.))
                    .child(status)
                    .on_click(click)
                    .into_any_element()
            }
        }
    }

    /// Timestamps seek, YouTube links play here and other links open in the browser. Tab reaches
    /// them once the whole text shows.
    fn comment_text(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let comments = &mut self.player_page.comments;
        let entry = &comments.entries[index];
        let cut = entry.cut();
        let comment = &entry.thread.comment;
        let links: Vec<_> = shown_links(comment, &comments.track).cloned().collect();
        let text = SharedString::from(comment.text.clone());
        let text = match comments.measured_width {
            Some(panel) => {
                let width = comment_text_width(panel, entry.depth);
                BrokenText::new(text, &sized_style(14., window), width, window)
            }
            None => BrokenText::unbroken(text),
        };
        if links.is_empty() {
            return text!(id = ("comment-text", index), text.text).into_any_element();
        }
        let links = text.links(links);
        let highlights = links.iter().map(|(range, _)| {
            (
                range.clone(),
                HighlightStyle {
                    color: Some(rgb(0x3ea6ff).into()),
                    ..Default::default()
                },
            )
        });
        let spoken = text.text.clone();
        let text = StyledText::new(text.text).with_highlights(highlights);
        #[cfg(all(test, unix))]
        crate::app::native_tests::keyboard::observe_comment_text(text.layout(), cx);
        let music = cx.weak_entity();
        let follow = move |link: &CommentLink, cx: &mut App| match link {
            CommentLink::Web(url) => cx.open_url(url.as_str()),
            CommentLink::YouTube(link) => {
                let _ = music.update(cx, |view, cx| view.follow_link(link.clone(), cx));
            }
            CommentLink::Timestamp { video_id, seconds } => {
                let _ = music.update(cx, |view, cx| {
                    if view
                        .library
                        .queue
                        .current()
                        .is_some_and(|track| &track.id == video_id)
                    {
                        view.play_from_timestamp(None, f64::from(*seconds), cx);
                    }
                });
            }
        };
        let focus = (0..if cut { 0 } else { links.len() })
            .map(|link| comments.handle(Control::Link(index, link), cx))
            .collect();
        keyboard_text_links(
            ("comment-text", index),
            text,
            spoken,
            links,
            focus,
            follow,
            window,
            cx,
        )
    }

    fn comment_reply_toggle(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let entry = &self.player_page.comments.entries[index];
        let expanded = entry.replies_open;
        let label = if expanded {
            "Hide replies".to_owned()
        } else if entry.thread.replies_label.is_empty() {
            "Replies".to_owned()
        } else {
            entry.thread.replies_label.clone()
        };
        let focus = self.player_page.comments.handle(Control::Toggle(index), cx);
        let generation = self.player_page.comments.generation.clone();
        self.comment_reply_button(("comment-replies", index), &focus, label, expanded)
            .on_click(cx.listener(move |view, _, _, cx| {
                let state = &mut view.player_page.comments;
                if Rc::ptr_eq(&state.generation, &generation) {
                    state.set_replies_open(index, !expanded);
                    view.content_view.update(cx, |_, cx| cx.notify());
                }
            }))
            .into_any_element()
    }

    fn comment_reply_button(
        &self,
        id: (&'static str, usize),
        focus: &FocusHandle,
        label: String,
        expanded: bool,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .track_focus(focus)
            .keyboard_control(self.theme)
            .h(px(36.))
            .ml(px(-16.))
            .pl(px(16.))
            .pr(px(10.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(18.))
            .text_size(px(14.))
            .line_height(px(20.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(0xf1f1f1))
            .cursor_pointer()
            .hover(|style| style.bg(gpui::white().opacity(0.1)))
            .child(label)
            .child(icon(
                if expanded {
                    "expand-less"
                } else {
                    "expand-more"
                },
                24.,
                rgb(0xf1f1f1).into(),
            ))
    }

    /// Each virtual row paints the part of its ancestors' thread lines that crosses it.
    fn comment_guides(&self, row: Row) -> Option<Div> {
        let index = match row {
            Row::Comment(index) | Row::Replies(index) | Row::Toggle(index) => index,
            Row::Header | Row::More => return None,
        };
        let entry = &self.player_page.comments.entries[index];
        let depth = entry.depth;
        let stroke = rgb(0x3f3f3f);
        let radius = |depth| if depth == 0 { 18. } else { 12. };
        let line = |depth| {
            div()
                .absolute()
                .left(px(comment_indent(depth) + radius(depth)))
        };
        let straight = |depth| line(depth).bottom_0().w(px(1.)).bg(stroke);
        let elbow = |depth| {
            line(depth)
                .w(px(radius(depth)))
                .border_l_1()
                .border_b_1()
                .border_color(stroke)
                .rounded_bl(px(16.))
        };
        let ancestors = (0..depth).rev().map(|depth| straight(depth).top_0());
        let parent = match row {
            Row::Comment(_) if depth > 0 => Some(elbow(depth - 1).top_0().h(px(12.))),
            _ => None,
        };
        let branch = match row {
            Row::Comment(_) if entry.has_replies() => {
                let (top, bottom) = if depth == 0 { (40., 42.) } else { (28., 30.) };
                let segment = if entry.replies_open {
                    straight(depth)
                } else {
                    elbow(depth).bottom(px(bottom))
                };
                Some(segment.top(px(top)))
            }
            Row::Replies(_) if entry.has_replies() => Some(straight(depth).top_0()),
            Row::Toggle(_) => Some(elbow(depth).top_0().h(px(30.))),
            _ => None,
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .children(ancestors)
                .children(parent)
                .children(branch),
        )
    }

    fn comment_row(
        &mut self,
        index: usize,
        animation: &Rc<CommentAnimationPaint>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = &self.player_page.comments.entries[index];
        let comment = entry.thread.comment.clone();
        let expanded = entry.expanded;
        let generation = self.player_page.comments.generation.clone();
        let depth = entry.depth;
        let open = entry.replies_open;
        let has_replies = entry.has_replies();
        let long = entry.long;
        let cut = entry.cut();
        let read_focus = long.then(|| self.player_page.comments.handle(Control::Read(index), cx));
        let toggle = (has_replies && !open).then(|| {
            let anchor = self
                .player_page
                .comments
                .reply_anchor
                .take_if(|(parent, _)| *parent == index);
            div()
                .h(px(48.))
                .pt(px(REPLY_TOGGLE_TOP))
                .flex()
                .child(self.comment_reply_toggle(index, cx))
                .when_some(anchor, |row, (_, top)| {
                    row.on_children_prepainted(move |children, window, _| {
                        let mut viewport = window.content_mask().bounds;
                        viewport.origin.y += children[0].top() - top;
                        window.request_autoscroll(viewport);
                    })
                })
        });
        let badged = comment.creator || comment.badge.is_some();
        let author = self.comment_author(index, &comment, cx);
        let toolbar = self.comment_toolbar(index, &comment, cx);
        let editor = self
            .comment_editor(Target::Reply(index), window, cx)
            .map(|editor| div().mt(px(8.)).child(editor));
        let guides = self.comment_guides(Row::Comment(index));
        let text = self.comment_text(index, window, cx);
        let art = self.art(
            comment.avatar.as_deref(),
            if depth == 0 { 36. } else { 24. },
            ArtworkShape::Circle,
        );
        let image = comment
            .image
            .map(|image| self.comment_image(image, comment.id, animation.clone(), cx));
        div()
            .relative()
            .w_full()
            .pb(px(if depth > 0 || open { 12. } else { 24. }))
            .pl(px(comment_indent(depth)))
            .pr(px(COMMENT_END))
            .flex()
            .items_start()
            .gap(px(16.))
            .children(guides)
            .child(art)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .text_size(px(14.))
                    .line_height(px(20.))
                    .text_color(rgb(0xf1f1f1))
                    .when_some(comment.pinned, |body, pinned| {
                        body.child(
                            div()
                                .mb(px(8.))
                                .text_size(px(12.))
                                .line_height(px(18.))
                                .text_color(rgb(0xaaaaaa))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .ml(px(-2.))
                                .child(icon("comment-pin", 12., rgb(0xf1f1f1).into()))
                                .child(text!(id = ("comment-pinned", index), pinned)),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_start()
                            .gap(px(4.))
                            .min_h(px(20.))
                            .mb(px(2.))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .child(author)
                            .child(
                                div()
                                    .when(badged, |published| published.mt(px(1.)))
                                    .text_color(rgb(0xaaaaaa))
                                    .child(text!(
                                        id = ("comment-published", index),
                                        comment.published
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .whitespace_normal()
                            .hanging_space(14.)
                            .when(cut, |text| text.max_h(px(80.)).overflow_hidden())
                            .child(text),
                    )
                    .when(long, |body| {
                        body.child(
                            div()
                                .id(("comment-expand", index))
                                .role(Role::Button)
                                .aria_label(if expanded { "Show less" } else { "Read more" })
                                .when_some(read_focus, |body, focus| body.track_focus(&focus))
                                .keyboard_control(self.theme)
                                .cursor_pointer()
                                .text_color(rgb(0xaaaaaa))
                                .font_weight(FontWeight::MEDIUM)
                                .child(if expanded { "Show less" } else { "Read more" })
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    let state = &mut view.player_page.comments;
                                    if Rc::ptr_eq(&state.generation, &generation) {
                                        state.entries[index].expanded = !expanded;
                                        state.rebuild_controls();
                                        state.list.remeasure();
                                        view.content_view.update(cx, |_, cx| cx.notify());
                                    }
                                })),
                        )
                    })
                    .children(image)
                    .children(toolbar)
                    .children(editor)
                    .children(toggle),
            )
            .into_any_element()
    }

    /// The author's name and badge, which open their channel. The video's owner stands out
    /// on a light pill.
    fn comment_author(
        &mut self,
        index: usize,
        comment: &Comment,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let color = rgb(if comment.creator { 0x0f0f0f } else { 0xf1f1f1 });
        let badge = comment.badge.map(|badge| match badge {
            AuthorBadge::Artist => "badge-artist",
            AuthorBadge::Verified => "badge-verified",
        });
        let badged = comment.creator || badge.is_some();
        let author = div()
            .id(("comment-author", index))
            .h(px(20.))
            .when(badged, |author| author.py(px(1.)).mb(px(2.)))
            .when(comment.creator, |author| {
                author.px(px(6.)).rounded_full().bg(rgb(0xf1f1f1))
            })
            .flex()
            .gap(px(4.))
            .text_color(color)
            .font_weight(FontWeight::MEDIUM)
            .child(left_to_right(comment.author.clone()))
            .children(badge.map(|badge| div().mt(px(3.)).child(icon(badge, 12., color.into()))));
        let Some(channel) = comment.channel.clone() else {
            return author;
        };
        let focus = self.player_page.comments.handle(Control::Author(index), cx);
        let route = Route::Browse(channel);
        author
            .role(Role::Link)
            .aria_label(comment.author.clone())
            .track_focus(&focus)
            .keyboard_control(self.theme)
            .cursor_pointer()
            .page_link(route.clone(), cx)
            .on_click(cx.listener(move |view, _, _, cx| view.navigate(route.clone(), cx)))
    }

    fn comment_toolbar(
        &mut self,
        index: usize,
        comment: &Comment,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let state = &mut self.player_page.comments;
        let toolbar = &comment.toolbar;
        let vote = comment.vote;
        let likes = like_label(comment);
        let has_actions =
            toolbar.like.is_some() || toolbar.dislike.is_some() || toolbar.reply.is_some();
        if !has_actions && likes.is_none() {
            return None;
        }
        let like = toolbar
            .like
            .is_some()
            .then(|| (state.handle(Control::Like(index), cx), vote == Vote::Like));
        let dislike = toolbar.dislike.is_some().then(|| {
            (
                state.handle(Control::Dislike(index), cx),
                vote == Vote::Dislike,
            )
        });
        let reply = toolbar
            .reply
            .is_some()
            .then(|| state.handle(Control::Reply(index), cx));
        let generation = state.generation.clone();
        let theme = self.theme;
        let thumb = |like: bool, focus: FocusHandle, active: bool| {
            let generation = generation.clone();
            let press = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                if Rc::ptr_eq(&view.player_page.comments.generation, &generation) {
                    view.press_comment_vote(index, like, window, cx);
                }
            };
            let (id, label, glyph) = match (like, active) {
                (true, false) => ("comment-like", "Like", "thumb-up"),
                (true, true) => ("comment-like", "Like", "thumb-up-filled"),
                (false, false) => ("comment-dislike", "Dislike", "thumb-down"),
                (false, true) => ("comment-dislike", "Dislike", "thumb-down-filled"),
            };
            shape_button(
                (id, index),
                icon(glyph, 16., rgb(0xf1f1f1).into()),
                hover_fill(),
                theme,
            )
            .size(px(32.))
            .track_focus(&focus)
            .hint(label, theme)
            .aria_toggled(active.into())
            .on_a11y_action(AccessibleAction::Click, assistive_press(cx, press.clone()))
            .on_click(cx.listener(move |view, _, window, cx| press(view, window, cx)))
        };
        let row = div()
            .mt(px(4.))
            .when(like.is_some() || likes.is_none(), |row| row.ml(px(-8.)))
            .when(has_actions, |row| row.h(px(32.)))
            .flex()
            .items_center()
            .text_size(px(12.))
            .line_height(px(18.))
            .children(like.map(|(focus, active)| thumb(true, focus, active)))
            .children(likes.map(|label| div().mr(px(8.)).text_color(rgb(0xaaaaaa)).child(label)))
            .children(dislike.map(|(focus, active)| thumb(false, focus, active)))
            .children(reply.map(|focus| {
                let open = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    if Rc::ptr_eq(&view.player_page.comments.generation, &generation) {
                        view.open_comment_draft(Target::Reply(index), window, cx);
                    }
                };
                div()
                    .id(("comment-reply", index))
                    .role(Role::Button)
                    .aria_label("Reply")
                    .track_focus(&focus)
                    .icon_keyboard_control()
                    .ml(px(8.))
                    .h(px(32.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .rounded_full()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xf1f1f1))
                    .cursor_pointer()
                    .hover(|style| style.bg(hover_fill()))
                    .child("Reply")
                    .on_a11y_action(AccessibleAction::Click, assistive_press(cx, open.clone()))
                    .on_click(cx.listener(move |view, _, window, cx| open(view, window, cx)))
            }));
        Some(row)
    }

    fn comment_image(
        &mut self,
        image: CommentImage,
        id: String,
        animation: Rc<CommentAnimationPaint>,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let width = (128. * image.aspect_ratio).min(228.).round().max(1.);
        let height = (width / image.aspect_ratio).round().clamp(1., 128.);
        let dimensions = gpui::size(px(width), px(height));
        let animation_count = if cx.reduce_motion() {
            0
        } else {
            self.player_page.comments.image_count
        };
        let image = self
            .artwork
            .get_comment_image(&image.url, dimensions, animation_count);
        div().mt(px(6.)).child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| {
                    let Some(image) = image else {
                        return;
                    };
                    if bounds.intersect(&window.content_mask().bounds).is_empty() {
                        return;
                    }
                    let frame = if image.frame_count() > 1
                        && window.is_window_active()
                        && !cx.reduce_motion()
                    {
                        let (time, through) = animation.sample_time();
                        let playback =
                            window.use_keyed_state(id, cx, |_, _| CommentImagePlayback::default());
                        let (frame, next) = playback
                            .update(cx, |playback, _| playback.frame_at(&image, time, through));
                        animation.request(next);
                        frame
                    } else {
                        0
                    };
                    let _ = window.paint_image(
                        bounds,
                        bounds,
                        gpui::Corners::all(px(8.)),
                        image,
                        frame,
                        false,
                    );
                },
            )
            .w(dimensions.width)
            .max_w_full()
            .aspect_ratio(width / height),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::session;
    use super::{CommentAnimationPaint, CommentImagePlayback, Load, Pending, PlayerPage, State};
    use crate::song_text;
    use std::time::{Duration, Instant};
    // The native window check needs an isolated Linux desktop; see CONTRIBUTING.md.
    #[cfg(unix)]
    use {
        super::{Control, PlayerTab},
        crate::{
            app::{
                CatalogTarget, Music, Overlay, Startup,
                native_tests::{
                    isolate, left_click,
                    render::{capture, key, wait_for_presented_frame},
                },
            },
            song_text::Content as SongText,
        },
        anyhow::{Context as _, Result, ensure},
        gpui::{
            AppContext, AsyncApp, Bounds, TitlebarOptions, WindowBounds, WindowHandle, WindowKind,
            WindowOptions, point, px, size,
        },
    };

    #[test]
    fn animation_wakes_at_the_earliest_deadline_and_batches_only_nearby_frames() {
        let clip = |delays: [u32; 2]| {
            gpui::RenderImage::new(Vec::from(delays.map(|ms| {
                image::Frame::from_parts(
                    image::RgbaImage::new(1, 1),
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(ms, 1),
                )
            })))
        };
        let time = Instant::now();
        let at = |ms| time + Duration::from_millis(ms);
        let images = [clip([40, 60]), clip([48, 72]), clip([68, 30])];
        let mut playback = images.each_ref().map(|_| CommentImagePlayback::default());
        let first = CommentAnimationPaint::default();
        let time_and_limit = |paint: &CommentAnimationPaint, time| {
            paint.time.set(Some(time));
            paint.sample_time()
        };
        let (time, through) = time_and_limit(&first, time);
        for (playback, image) in playback.iter_mut().zip(&images) {
            let (frame, next) = playback.frame_at(image, time, through);
            assert_eq!(frame, 0);
            first.request(next);
        }
        assert_eq!(first.next_frame.get(), Some(at(40)));
        assert_eq!(time_and_limit(&first, at(40)), (at(40), at(40)));

        let batch = CommentAnimationPaint::default();
        batch.timer_fired.set(true);
        let (time, through) = time_and_limit(&batch, at(40));
        for ((playback, image), (frame, next)) in
            playback
                .iter_mut()
                .zip(&images)
                .zip([(1, at(100)), (1, at(120)), (0, at(68))])
        {
            assert_eq!(playback.frame_at(image, time, through), (frame, next));
            batch.request(next);
        }
        assert_eq!(batch.next_frame.get(), Some(at(68)));
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires a native window, private D-Bus and isolated runtime/data; set YT_MUSIC_NATIVE_TESTS=1"]
    fn native_comment_timestamp_seeks_the_song_it_names() -> Result<()> {
        use crate::app::native_tests::keyboard::CommentTextLayout;

        isolate()?;
        let (finished, result) = async_channel::bounded::<Result<()>>(1);
        gpui_platform::application().with_assets(crate::assets::Assets).run(move |cx| {
            crate::assets::load_fonts(cx).unwrap();
            crate::input::init(cx);
            cx.set_global(CommentTextLayout::default());
            let window = cx.open_window(WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(20.), px(20.)), size(px(1280.), px(800.))))),
                titlebar: Some(TitlebarOptions { title: Some("Comment timestamp test".into()), ..Default::default() }),
                focus: false,
                kind: WindowKind::PopUp,
                ..Default::default()
            }, |window, cx| cx.new(|cx| {
                let mut music = Music::new(Startup::Guest, None, window, cx);
                for target in CatalogTarget::ALL { music.catalog_requests.cancel(target); }
                // Without a player, starting a song only records where it would start.
                music.player = None;
                music.library.volume = 0.;
                music.library.video = false;
                let song: crate::catalog::Track = serde_json::from_value(serde_json::json!({"id":"fJ9rUzIMcZQ", "title":"Bohemian Rhapsody", "artist":"Queen"})).unwrap();
                music.library.queue.replace(vec![song.clone()], 0);
                music.player_open = true;
                music.select_player_tab(PlayerTab::Comments, cx);
                let mut response: serde_json::Value = serde_json::from_str(include_str!("../../fixtures/comments/initial.json")).unwrap();
                let mutations = &mut response["frameworkUpdates"]["entityBatchUpdate"]["mutations"];
                for (index, video) in ["fJ9rUzIMcZQ", "another-song"].into_iter().enumerate() {
                    mutations[index]["payload"]["commentEntityPayload"]["properties"]["content"] = serde_json::json!({
                        "content": "3:08 this is the part",
                        "commandRuns": [{"startIndex": 0, "length": 4, "onTap": {"innertubeCommand": {
                            "watchEndpoint": {"videoId": video, "startTimeSeconds": 188}}}}]
                    });
                }
                let state = &mut music.player_page.comments;
                state.track = song.id;
                state.apply(crate::comments::parse_page(&response, None).unwrap(), Load::Initial);
                music
            })).unwrap();
            cx.spawn(async move |cx| {
                let outcome: Result<()> = async {
                    wait_for_presented_frame(window, cx).await;
                    // Only the comment about the playing song draws a link.
                    let link = cx.update(|cx| cx.global::<CommentTextLayout>().0.clone()).context("no comment drew a timestamp link")?;
                    let position = link.position_for_index(1).context("timestamp not laid out")? + point(px(1.), px(6.));
                    cx.update_window(window.into(), |_, window, cx| {
                        for event in left_click(position) {
                            window.dispatch_event(event, cx);
                        }
                    })?;
                    window.update(cx, |music, _, _| {
                        ensure!(music.position == 188., "the timestamp did not seek: {}", music.position);
                        ensure!(music.library.queue.current().is_some_and(|song| song.id == "fJ9rUzIMcZQ"));
                        Ok(())
                    })??;
                    window.update(cx, |music, window, cx| {
                        music.position = 0.;
                        music.player_page.comments.focus_control(Control::Author(0), window, cx);
                    })?;
                    wait_for_presented_frame(window, cx).await;
                    for name in ["tab", "enter"] {
                        key(window, cx, name).await;
                    }
                    window.update(cx, |music, _, _| {
                        ensure!(music.position == 188., "Tab and Enter did not follow the timestamp: {}", music.position);
                        Ok(())
                    })??;
                    Ok(())
                }.await;
                let _ = finished.send(outcome).await;
                cx.update(|cx| cx.quit());
            }).detach();
        });
        result
            .recv_blocking()
            .context("Comment timestamp check did not finish")?
    }

    #[test]
    fn account_reset_cancels_comments_and_discards_their_controls_and_tokens() {
        let (worker, _events) = song_text::Worker::start();
        let mut page = PlayerPage::new(worker);
        page.comments.session = Some(session("old"));
        page.comments.pending = Some(Pending {
            id: 8,
            load: Load::Initial,
        });
        page.comments.apply(
            crate::comments::parse_page(
                &serde_json::from_str(include_str!("../../fixtures/comments/initial.json"))
                    .unwrap(),
                None,
            )
            .unwrap(),
            Load::Initial,
        );
        page.reset_account();
        assert!(page.comments.pending.is_none());
        assert!(page.comments.entries.is_empty() && page.comments.sorts.is_empty());
        assert!(page.comments.continuation.is_none() && page.comments.controls.is_empty());
        assert!(page.comments.session.is_none());
    }

    #[test]
    fn superseded_track_and_account_completions_cannot_show_comments_or_refresh_the_new_session() {
        let original = session("first");
        let second = session("second");
        let pending = || {
            let mut state = State::new();
            state.track = "first-track".into();
            state.session = Some(original.clone());
            state.pending = Some(Pending {
                id: 7,
                load: Load::Initial,
            });
            state
        };
        let rejected = || song_text::Event {
            id: 7,
            result: Err("Rejected old account".into()),
            session_rejected: true,
        };
        let mut state = pending();
        assert_eq!(
            state.complete(rejected(), Some(&second), Some("first-track")),
            None
        );
        assert!(state.error.is_none());
        let mut state = pending();
        assert_eq!(
            state.complete(rejected(), Some(&original), Some("new-track")),
            None
        );
        assert!(state.error.is_none());
        let mut state = pending();
        assert_eq!(
            state.complete(rejected(), Some(&original), Some("first-track")),
            Some(true)
        );
        assert!(state.error.is_some());
    }

    #[test]
    fn late_replies_keep_the_comment_being_read_at_the_same_offset() {
        let page = |fixture: &str| {
            crate::comments::parse_page(&serde_json::from_str(fixture).unwrap(), None).unwrap()
        };
        let mut state = State::new();
        state.apply(
            page(include_str!("../../fixtures/comments/initial.json")),
            Load::Initial,
        );
        state.set_replies_open(0, true);
        state.list.scroll_to(gpui::ListOffset {
            item_ix: 4,
            offset_in_item: gpui::px(13.),
        });
        state.apply(
            page(include_str!("../../fixtures/comments/replies.json")),
            Load::Replies(0),
        );
        let top = state.list.logical_scroll_top();
        assert!(matches!(state.rows[top.item_ix], super::Row::Comment(1)));
        assert_eq!(top.offset_in_item, gpui::px(13.));
    }

    #[test]
    fn appending_comments_preserves_measured_prefix_until_width_changes() {
        let page = |fixture: &str| {
            crate::comments::parse_page(&serde_json::from_str(fixture).unwrap(), None).unwrap()
        };
        let mut state = State::new();
        state.apply(
            page(include_str!("../../fixtures/comments/initial.json")),
            Load::Initial,
        );
        let initial_len = state.entries.len();
        state.measured_width = Some(gpui::px(500.));
        state.measured_count = initial_len;

        state.apply(
            page(include_str!("../../fixtures/comments/replies.json")),
            Load::Replies(0),
        );
        assert!(state.entries.len() > initial_len);
        assert_eq!(state.measured_width, Some(gpui::px(500.)));
        assert_eq!(state.measured_count, initial_len);

        state.apply(
            page(include_str!("../../fixtures/comments/initial.json")),
            Load::Initial,
        );
        assert_eq!(state.measured_count, 0);
    }

    #[test]
    fn a_like_count_needs_a_label_without_the_button() {
        let mut page = crate::comments::parse_page(
            &serde_json::from_str(include_str!("../../fixtures/comments/replies.json")).unwrap(),
            None,
        )
        .unwrap();
        let comment = &mut page.comments[0].comment;
        assert_eq!(super::like_label(comment).as_deref(), Some("1.2K likes"));
        comment.likes = "1".into();
        assert_eq!(super::like_label(comment).as_deref(), Some("1 like"));
        comment.toolbar.like = Some(crate::comments::CommentAction::SignIn);
        assert_eq!(super::like_label(comment).as_deref(), Some("1"));
        comment.likes.clear();
        assert_eq!(super::like_label(comment), None);
    }

    #[test]
    fn an_empty_reply_page_has_nothing_to_hide_or_retry() {
        for message in [None, Some("Replies are unavailable.".to_owned())] {
            let mut state = State::new();
            let initial =
                serde_json::from_str(include_str!("../../fixtures/comments/initial.json")).unwrap();
            state.apply(
                crate::comments::parse_page(&initial, None).unwrap(),
                Load::Initial,
            );
            state.set_replies_open(0, true);
            state.apply(
                super::Page {
                    message,
                    ..Default::default()
                },
                Load::Replies(0),
            );
            assert!(state.control_row(super::Control::Replies(0)).is_none());
            assert!(state.control_row(super::Control::Toggle(0)).is_none());
        }
    }

    #[test]
    fn repeated_pages_stop_paging_instead_of_refetching_forever() {
        let page = || {
            crate::comments::parse_page(
                &serde_json::from_str(include_str!("../../fixtures/comments/initial.json"))
                    .unwrap(),
                None,
            )
            .unwrap()
        };
        let mut state = State::new();
        state.apply(page(), Load::Initial);
        assert!(state.continuation.is_some());
        state.apply(page(), Load::More);
        assert_eq!(state.roots.len(), 2);
        assert!(state.continuation.is_none());
    }

    #[test]
    fn dedup_splice_diff_and_focus_pruning_handle_more_replies_and_toggles() {
        use super::{Control, Row, diff_rows, prune_focus};
        use std::collections::HashMap;

        let parse = |fixture: &str| {
            crate::comments::parse_page(&serde_json::from_str(fixture).unwrap(), None).unwrap()
        };
        let initial = parse(include_str!("../../fixtures/comments/initial.json"));
        let template = initial.comments[0].clone();
        let make_thread = |id: &str, text: &str| {
            let mut thread = template.clone();
            thread.comment.id = id.to_owned();
            thread.comment.text = text.to_owned();
            thread.replies = None;
            thread.children.clear();
            thread
        };

        let mut state = State::new();
        state.apply(initial, Load::Initial);
        let original_roots = state.roots.len();
        let existing_id = state.entries[state.roots[0]].thread.comment.id.clone();
        state.apply(
            super::Page {
                comments: vec![
                    make_thread(&existing_id, "duplicate root"),
                    make_thread("fresh-a", "short"),
                    make_thread("fresh-a", "duplicate within batch"),
                    make_thread("fresh-b", "also short"),
                ],
                ..Default::default()
            },
            Load::More,
        );
        assert_eq!(state.roots.len(), original_roots + 2);
        assert_eq!(state.list.item_count(), state.rows.len());

        // Scroll to root 1 before loading replies for root 0; splice shifts anchor cleanly.
        state.set_replies_open(0, true);
        let root1_row = state
            .rows
            .iter()
            .position(|row| matches!(row, Row::Comment(1)))
            .unwrap();
        state.list.scroll_to(gpui::ListOffset {
            item_ix: root1_row,
            offset_in_item: gpui::px(9.),
        });
        state.apply(
            super::Page {
                comments: vec![
                    make_thread("reply-a", "first reply"),
                    make_thread("reply-a", "dup reply in batch"),
                    make_thread("reply-b", "second reply"),
                ],
                ..Default::default()
            },
            Load::Replies(0),
        );
        assert_eq!(state.entries[0].replies.len(), 2);
        let top = state.list.logical_scroll_top();
        assert!(matches!(state.rows[top.item_ix], Row::Comment(1)));
        assert_eq!(top.offset_in_item, gpui::px(9.));
        state.apply(
            super::Page {
                comments: vec![make_thread("reply-a", "dup across pages")],
                ..Default::default()
            },
            Load::Replies(0),
        );
        assert_eq!(state.entries[0].replies.len(), 2);

        let before = vec![Row::Header, Row::Comment(0), Row::Comment(1), Row::More];
        let appended = vec![
            Row::Header,
            Row::Comment(0),
            Row::Comment(1),
            Row::Comment(2),
            Row::Comment(3),
            Row::More,
        ];
        assert_eq!(
            diff_rows(&before, &appended, |row| matches!(row, Row::More)),
            Some((3..4, 3))
        );
        let expanded = vec![
            Row::Header,
            Row::Comment(0),
            Row::Comment(2),
            Row::Toggle(0),
            Row::Comment(1),
            Row::More,
        ];
        assert_eq!(
            diff_rows(&before, &expanded, |row| matches!(row, Row::Comment(0))),
            Some((1..2, 3))
        );
        assert_eq!(diff_rows(&before, &before, |_| false), None);

        let mut focus = HashMap::from([
            (Control::Sort, 1),
            (Control::SortOption(0), 2),
            (Control::Read(0), 3),
            (Control::Read(99), 4),
            (Control::Toggle(0), 5),
            (Control::More, 6),
        ]);
        prune_focus(
            &mut focus,
            &[(1, Control::Read(0)), (2, Control::Toggle(0))],
        );
        assert!(focus.contains_key(&Control::Sort));
        assert!(focus.contains_key(&Control::SortOption(0)));
        assert!(focus.contains_key(&Control::Read(0)));
        assert!(focus.contains_key(&Control::Toggle(0)));
        assert!(!focus.contains_key(&Control::Read(99)));
        assert!(!focus.contains_key(&Control::More));
    }

    #[test]
    fn measure_skips_shaping_short_and_multiline_comments_and_caches_unwrapped_widths() {
        use super::Control;

        let initial = crate::comments::parse_page(
            &serde_json::from_str(include_str!("../../fixtures/comments/initial.json")).unwrap(),
            None,
        )
        .unwrap();
        let template = initial.comments[0].clone();
        let make = |id: &str, text: &str| {
            let mut thread = template.clone();
            thread.comment.id = id.to_owned();
            thread.comment.text = text.to_owned();
            thread.replies = None;
            thread.children.clear();
            thread
        };
        let mut state = State::new();
        state.apply(
            super::Page {
                comments: vec![
                    make("tiny", "hi!"),
                    make("short-ascii", "Great track!"),
                    make("five-lines", "1\n2\n3\n4\n5"),
                    make("medium-unicode", &"é".repeat(20)),
                    make("long-wrapping", &"word ".repeat(60)),
                ],
                ..Default::default()
            },
            Load::Initial,
        );

        let mut layout_calls = 0usize;
        let mut shape_calls = 0usize;
        state.measure_with(
            gpui::px(500.),
            |line| {
                layout_calls += 1;
                line.chars().count() as f32 * 8.
            },
            |text, available| {
                shape_calls += 1;
                let lines = text
                    .split('\n')
                    .map(|line| {
                        ((line.chars().count() as f32 * 8.) / f32::from(available))
                            .ceil()
                            .max(1.)
                    })
                    .sum::<f32>();
                Some(lines > 4.)
            },
        );
        // tiny, short-ascii, and five-lines decide without layout_line or shape_text.
        assert!(!state.entries[0].long);
        assert!(!state.entries[1].long);
        assert!(state.entries[2].long);
        assert!(!state.entries[3].long);
        assert!(state.entries[4].long);
        assert_eq!(layout_calls, 2);
        assert_eq!(shape_calls, 1);
        assert!(state.control_row(Control::Read(2)).is_some());
        assert!(state.control_row(Control::Read(4)).is_some());

        // Resizing slightly narrower reuses cached max_line_width: 0 layout_line calls,
        // and only the actually-wrapping comment calls shape_text.
        layout_calls = 0;
        shape_calls = 0;
        state.measure_with(
            gpui::px(480.),
            |line| {
                layout_calls += 1;
                line.chars().count() as f32 * 8.
            },
            |text, available| {
                shape_calls += 1;
                let lines = text
                    .split('\n')
                    .map(|line| {
                        ((line.chars().count() as f32 * 8.) / f32::from(available))
                            .ceil()
                            .max(1.)
                    })
                    .sum::<f32>();
                Some(lines > 4.)
            },
        );
        assert_eq!(layout_calls, 0);
        assert_eq!(shape_calls, 1);
        assert_eq!(state.list.item_count(), state.rows.len());
    }

    #[cfg(unix)]
    fn check_comment_window(
        check: impl AsyncFnOnce(WindowHandle<Music>, &mut AsyncApp) + 'static,
    ) -> Result<()> {
        isolate()?;
        let (finished, result) = async_channel::bounded(1);
        gpui_platform::application()
            .with_assets(crate::assets::Assets)
            .run(move |cx| {
                crate::assets::load_fonts(cx).unwrap();
                crate::input::init(cx);
                let window = cx
                    .open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                                point(px(20.), px(20.)),
                                size(px(1280.), px(800.)),
                            ))),
                            focus: false,
                            kind: WindowKind::PopUp,
                            ..Default::default()
                        },
                        |window, cx| {
                            cx.new(|cx| {
                                let mut music = Music::new(Startup::Guest, None, window, cx);
                                for target in CatalogTarget::ALL {
                                    music.catalog_requests.cancel(target);
                                }
                                music.player = None;
                                music.library.volume = 0.;
                                let songs =
                                    crate::queue_source::tests::watch(&["aaaaaaaaaaa"], None, None)
                                        .queue;
                                music.library.queue.replace(songs, 0);
                                music.player_open = true;
                                music
                            })
                        },
                    )
                    .unwrap();
                cx.spawn(async move |cx| {
                    check(window, cx).await;
                    finished.send(()).await.unwrap();
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
        result
            .recv_blocking()
            .context("Comment check did not finish")
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires an isolated native window; uses fixture comments"]
    fn native_sort_stays_clickable_beside_a_large_comment_count() -> Result<()> {
        check_comment_window(async |window, cx| {
            window
                .update(cx, |music, window, cx| {
                    window.resize(size(px(936.), px(700.)));
                    music.seed_comments_for_render();
                    music.player_page.comments.count = "2,464,356 Comments".into();
                    music.select_player_tab(PlayerTab::Comments, cx);
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            let button = window
                .update(cx, |music, _, _| {
                    music.player_page.comments.sort_bounds.get()
                })
                .unwrap();
            cx.update_window(window.into(), |_, window, cx| {
                for event in left_click(button.center()) {
                    window.dispatch_event(event, cx);
                }
            })
            .unwrap();
            wait_for_presented_frame(window, cx).await;
            window
                .update(cx, |music, _, _| {
                    assert!(matches!(music.overlay_kind(), Some(Overlay::CommentSort)));
                })
                .unwrap();
            window
                .update(cx, |music, _, cx| {
                    music.player_page.comments.list.scroll_to(gpui::ListOffset {
                        item_ix: 1,
                        offset_in_item: px(0.),
                    });
                    cx.notify();
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            wait_for_presented_frame(window, cx).await;
            window
                .update(cx, |music, _, _| {
                    assert!(
                        music.overlay_kind().is_none(),
                        "scrolling the comments header off screen must close the sort menu"
                    );
                })
                .unwrap();
        })
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires an isolated native window; uses fixture comments"]
    fn native_comment_failures_retry_only_the_requested_page() -> Result<()> {
        check_comment_window(async |window, cx| {
            let requests = window
                .update(cx, |music, _, cx| {
                    let requests = music.player_page.worker.intercept();
                    music.seed_comments_for_render();
                    let state = &mut music.player_page.comments;
                    state.continuation = Some(
                        super::Continuation::from_response("more", &serde_json::json!({}), None)
                            .unwrap(),
                    );
                    state.set_replies_open(0, true);
                    music.select_player_tab(PlayerTab::Comments, cx);
                    requests
                })
                .unwrap();
            let requested = |token: &str| {
                let (id, (song_text::Query::Comments(page), _)) = requests.try_recv().unwrap()
                else {
                    panic!("Expected comments")
                };
                assert_eq!(page.token(), token);
                id
            };
            let fail = |id| song_text::Event {
                id,
                result: Err("Connection lost".into()),
                session_rejected: false,
            };
            wait_for_presented_frame(window, cx).await;
            window
                .update(cx, |music, window, cx| {
                    music.comments_loaded(fail(requested("replies-page")), cx);
                    music
                        .player_page
                        .comments
                        .focus_control(Control::More, window, cx);
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            let more = requested("more");
            window
                .update(cx, |music, window, cx| {
                    music
                        .player_page
                        .comments
                        .focus_control(Control::Sort, window, cx)
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            for k in ["enter", "down", "enter"] {
                key(window, cx, k).await;
            }
            window
                .update(cx, |music, _, cx| {
                    music.comments_loaded(fail(more), cx);
                    music.comments_loaded(fail(requested("new-sort")), cx);
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            // From Sort, past the comment box, to the retry.
            for k in ["tab", "tab", "enter"] {
                key(window, cx, k).await;
            }
            requested("new-sort");
        })
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires an isolated native window; uses fixture comments"]
    fn native_tabs_open_from_the_read_made_before_their_click() -> Result<()> {
        check_comment_window(async |window, cx| {
            let requests = window
                .update(cx, |music, _, cx| {
                    let requests = music.player_page.worker.intercept();
                    music.seed_comments_for_render();
                    music.player_page.comments = super::State::new();
                    let song = music.library.queue.current().unwrap().id.clone();
                    let watch = music.now_playing.insert(crate::queue_source::tests::watch(
                        &[&song],
                        None,
                        None,
                    ));
                    watch.related = Some("MPTRsynthetic".into());
                    watch.comments = Some(
                        super::Continuation::from_response(
                            "comments",
                            &serde_json::json!({}),
                            None,
                        )
                        .unwrap(),
                    );
                    music.select_player_tab(PlayerTab::UpNext, cx);
                    requests
                })
                .unwrap();
            let related = || {
                let (id, (song_text::Query::Related(_), _)) = requests.try_recv().unwrap() else {
                    panic!("Expected Related")
                };
                id
            };
            let fail = |id| song_text::Event {
                id,
                result: Err("Connection lost".into()),
                session_rejected: false,
            };
            wait_for_presented_frame(window, cx).await;

            // The click asks again after a failure nobody saw.
            window
                .update(cx, |music, _, cx| {
                    music.prepare_player_tab(PlayerTab::Related, cx);
                    music.player_details_loaded(fail(related()), cx);
                    music.prepare_player_tab(PlayerTab::Related, cx);
                    music.select_player_tab(PlayerTab::Related, cx);
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            related();
            assert!(requests.is_empty(), "the click waits for the same read");

            // Another tab chosen meanwhile loads instead, and both can still open.
            window
                .update(cx, |music, _, cx| {
                    music.prepare_player_tab(PlayerTab::Comments, cx);
                    assert!(requests.is_empty(), "tabs load one at a time");
                    music.select_player_tab(PlayerTab::UpNext, cx);
                    music.player_page.related = None;
                    music.prepare_player_tab(PlayerTab::Comments, cx);
                    let (_, (song_text::Query::Comments(_), _)) = requests.try_recv().unwrap()
                    else {
                        panic!("Expected comments")
                    };
                    music.select_player_tab(PlayerTab::Related, cx);
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            related();
            window
                .update(cx, |music, _, cx| {
                    music.select_player_tab(PlayerTab::Comments, cx);
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            assert!(matches!(
                requests.try_recv(),
                Ok((_, (song_text::Query::Comments(_), _)))
            ));
        })
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires an isolated native window; uses fixture comments"]
    fn native_show_more_replies_waits_for_the_reader() -> Result<()> {
        check_comment_window(async |window, cx| {
            let requests =
                window
                    .update(cx, |music, window, cx| {
                        let requests = music.player_page.worker.intercept();
                        music.seed_comments_for_render();
                        music.select_player_tab(PlayerTab::Comments, cx);
                        let state = &mut music.player_page.comments;
                        state.set_replies_open(0, true);
                        let mut response: serde_json::Value = serde_json::from_str(include_str!(
                            "../../fixtures/comments/replies.json"
                        ))
                        .unwrap();
                        response["onResponseReceivedEndpoints"][0]["appendContinuationItemsAction"]
                            ["continuationItems"][1] = serde_json::json!({
                            "continuationItemRenderer": {"button": {"buttonRenderer": {
                                "text": {"simpleText": "Show more replies"},
                                "command": {"continuationCommand": {"token":"reply-tail"}}
                            }}}
                        });
                        state.apply(
                            crate::comments::parse_page(&response, None).unwrap(),
                            Load::Replies(0),
                        );
                        state.focus_control(Control::Replies(0), window, cx);
                        state.pending = Some(Pending {
                            id: u64::MAX,
                            load: Load::More,
                        });
                        requests
                    })
                    .unwrap();
            wait_for_presented_frame(window, cx).await;
            assert!(
                requests.is_empty(),
                "scrolling to Show more must not fetch replies"
            );
            key(window, cx, "enter").await;
            assert!(requests.is_empty(), "one page of comments loads at a time");
            window
                .update(cx, |music, _, cx| {
                    music.player_page.comments.pending = None;
                    cx.notify();
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            let (_, (song_text::Query::Comments(page), _)) = requests
                .try_recv()
                .expect("the replies asked for load next")
            else {
                panic!("Expected replies")
            };
            assert_eq!(page.token(), "reply-tail");
        })
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires an isolated native window; synthetic account and fixture comments"]
    fn native_account_votes_show_at_once_and_go_back_when_youtube_refuses() -> Result<()> {
        use crate::comments::{CommentAction, Toolbar, Vote};
        check_comment_window(async |window, cx| {
            let (sender, commands) = async_channel::unbounded();
            window
                .update(cx, |music, window, cx| {
                    let account = session("voter");
                    music.account = Some(crate::account::Connection {
                        account: crate::catalog::Account {
                            name: "Synthetic account".into(),
                            handle: String::new(),
                            thumbnail: None,
                        },
                        session: account.clone(),
                    });
                    music.account_commands = sender;
                    music.seed_comments_for_render();
                    music.select_player_tab(PlayerTab::Comments, cx);
                    let state = &mut music.player_page.comments;
                    state.session = Some(account);
                    let send = |token: &str| Some(CommentAction::Send(token.into()));
                    for entry in &mut state.entries {
                        entry.thread.comment.toolbar = Toolbar {
                            like: send("like"),
                            unlike: send("unlike"),
                            dislike: send("dislike"),
                            undislike: send("undislike"),
                            reply: None,
                        };
                    }
                    state.rebuild(true);
                    state.focus_control(Control::Like(1), window, cx);
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            key(window, cx, "enter").await;
            let vote = window
                .update(cx, |music, window, _| {
                    let comment = &music.player_page.comments.entries[1].thread.comment;
                    assert_eq!(
                        comment.vote,
                        Vote::Like,
                        "the like shows before YouTube answers"
                    );
                    capture_panel(music, window, "account-liked");
                    let Ok(crate::account::Command::Apply { mutation, session }) =
                        commands.try_recv()
                    else {
                        panic!("Expected the vote to be sent");
                    };
                    assert!(matches!(
                        &*mutation,
                        crate::account::Mutation::VoteComment { action, previous: Vote::None, .. }
                            if action == "like"
                    ));
                    (mutation, session)
                })
                .unwrap();
            window
                .update(cx, |music, window, cx| {
                    music.account_event(
                        crate::account::Event::Applied {
                            session: vote.1,
                            mutation: vote.0,
                            result: Err("YouTube did not confirm your vote on the comment".into()),
                            session_rejected: false,
                        },
                        Some(window),
                        cx,
                    );
                    let comment = &music.player_page.comments.entries[1].thread.comment;
                    assert_eq!(comment.vote, Vote::None, "a refused like goes back");
                    assert!(
                        music
                            .error
                            .as_deref()
                            .is_some_and(|error| error.contains("vote"))
                    );
                })
                .unwrap();
        })
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires isolated X11 desktop/private D-Bus; set YT_MUSIC_NATIVE_TESTS=1"]
    fn native_account_comments_post_once_and_keep_the_draft_until_youtube_shows_it() -> Result<()> {
        use super::{Music, Target};
        use crate::account::{Command, Effect, Event, Mutation};
        use crate::comments::{CommentAction, Composer, MaybePosted};
        use gpui::{Context, Focusable, Window};
        check_comment_window(async |window, cx| {
            let (sender, commands) = async_channel::unbounded();
            let account = session("writer");
            window
                .update(cx, |music, window, cx| {
                    music.account = Some(crate::account::Connection {
                        account: crate::catalog::Account {
                            name: "Synthetic account".into(),
                            handle: String::new(),
                            thumbnail: None,
                        },
                        session: account.clone(),
                    });
                    music.account_commands = sender;
                    music.seed_comments_for_render();
                    music.select_player_tab(PlayerTab::Comments, cx);
                    let state = &mut music.player_page.comments;
                    state.session = Some(account.clone());
                    state.composer = Some(Composer {
                        avatar: None,
                        placeholder: "Add a comment...".into(),
                        submit: CommentAction::Send("comment-params".into()),
                    });
                    for entry in &mut state.entries {
                        entry.thread.comment.toolbar.reply =
                            Some(CommentAction::Send("reply-params".into()));
                    }
                    state.rebuild(true);
                    state.focus_control(Control::Compose, window, cx);
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            key(window, cx, "enter").await;
            wait_for_presented_frame(window, cx).await;
            key(window, cx, "ctrl-enter").await;
            let sent = |commands: &async_channel::Receiver<Command>| {
                let mut posts = Vec::new();
                while let Ok(Command::Apply { mutation, session }) = commands.try_recv() {
                    posts.push((mutation, session));
                }
                posts
            };
            window
                .update(cx, |music, window, cx| {
                    let state = &music.player_page.comments;
                    let draft = &state.drafts[&Target::Video];
                    assert!(draft.input.focus_handle(cx).is_focused(window));
                    assert!(sent(&commands).is_empty(), "an empty comment is not sent");
                    capture_panel(music, window, "account-composer");
                    draft
                        .input
                        .update(cx, |input, cx| input.set_value("Great song".into(), cx));
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            key(window, cx, "ctrl-enter").await;
            key(window, cx, "ctrl-enter").await;
            let post = |commands: &async_channel::Receiver<Command>| {
                let mut posts = sent(commands);
                assert_eq!(posts.len(), 1, "one press sends one post");
                posts.pop().unwrap()
            };
            let (mutation, sent_with) = post(&commands);
            assert!(
                matches!(&*mutation, Mutation::PostComment { video_id, params, text, parent: None }
                if video_id == "aaaaaaaaaaa" && params == "comment-params" && text == "Great song")
            );
            let answer = |music: &mut Music,
                          mutation: Box<Mutation>,
                          result: Result<Effect, String>,
                          window: &mut Window,
                          cx: &mut Context<Music>| {
                music.account_event(
                    Event::Applied {
                        session: sent_with.clone(),
                        mutation,
                        result,
                        session_rejected: false,
                    },
                    Some(window),
                    cx,
                )
            };
            window
                .update(cx, |music, window, cx| {
                    answer(music, mutation, Err(MaybePosted.to_string()), window, cx);
                    let draft = &music.player_page.comments.drafts[&Target::Video];
                    assert_eq!(draft.input.read(cx).value(), "Great song");
                    assert_eq!(
                        draft.error.as_deref(),
                        Some(MaybePosted.to_string().as_str())
                    );
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            window
                .update(cx, |music, window, _| {
                    capture_panel(music, window, "account-maybe-posted")
                })
                .unwrap();
            key(window, cx, "ctrl-enter").await;
            let (mutation, _) = post(&commands);
            window
                .update(cx, |music, window, cx| {
                    let mut thread = music.player_page.comments.entries[1].thread.clone();
                    thread.comment.id = "Ugposted".into();
                    thread.comment.text = "Shown by YouTube".into();
                    answer(
                        music,
                        mutation,
                        Ok(Effect::CommentPosted(Box::new(thread))),
                        window,
                        cx,
                    );
                    let state = &mut music.player_page.comments;
                    assert!(state.drafts.is_empty());
                    let first = &state.entries[state.roots[0]].thread.comment;
                    assert_eq!(
                        first.text, "Shown by YouTube",
                        "the list shows YouTube's copy"
                    );
                    assert!(state.focus[&Control::Compose].is_focused(window));
                    let reply = state.roots[1];
                    state.focus_control(Control::Reply(reply), window, cx);
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            key(window, cx, "enter").await;
            wait_for_presented_frame(window, cx).await;
            window
                .update(cx, |music, _, cx| {
                    let state = &music.player_page.comments;
                    let (target, draft) = state.drafts.iter().next().unwrap();
                    assert!(matches!(target, Target::Reply(_)));
                    draft
                        .input
                        .update(cx, |input, cx| input.set_value("Same".into(), cx));
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            window
                .update(cx, |music, window, _| {
                    capture_panel(music, window, "account-reply")
                })
                .unwrap();
            key(window, cx, "ctrl-enter").await;
            let (mutation, _) = post(&commands);
            assert!(
                matches!(&*mutation, Mutation::PostComment { params, text, parent: Some(_), .. }
                if params == "reply-params" && text == "Same")
            );
            window
                .update(cx, |music, window, cx| {
                    // A new sort drops the box while its reply is still being posted.
                    let state = &mut music.player_page.comments;
                    let target = *state.drafts.keys().next().unwrap();
                    state.drafts.clear();
                    music.open_comment_draft(target, window, cx);
                    let state = &music.player_page.comments;
                    state.drafts[&target]
                        .input
                        .update(cx, |input, cx| input.set_value("Again".into(), cx));
                    music.error = Some("Playback failed".into());
                    music.post_comment(target, cx);
                    assert_eq!(
                        music.player_page.comments.drafts[&target].error.as_deref(),
                        Some("Your last comment here is still being posted.")
                    );
                    assert_eq!(music.error.take().as_deref(), Some("Playback failed"));
                    assert!(sent(&commands).is_empty());
                    music.player_page.comments.drafts.clear();
                    music.player_page.comments.rebuild_controls();
                    music
                        .player_page
                        .comments
                        .focus_control(Control::Compose, window, cx);
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            key(window, cx, "enter").await;
            key(window, cx, "escape").await;
            window
                .update(cx, |music, window, cx| {
                    let state = &mut music.player_page.comments;
                    assert!(state.drafts.is_empty(), "Escape closes an idle box");
                    assert!(state.focus[&Control::Compose].is_focused(window));
                    music.open_comment_draft(Target::Video, window, cx);
                    music.player_page.renew_account(&session("writer"), cx);
                    assert!(
                        music
                            .player_page
                            .comments
                            .drafts
                            .contains_key(&Target::Video),
                        "a renewed session keeps the comment being written"
                    );
                    music.player_page.reset_account();
                    assert!(music.player_page.comments.drafts.is_empty());
                })
                .unwrap();
        })
    }

    #[cfg(unix)]
    async fn tab_through_toolbar(
        window: WindowHandle<Music>,
        cx: &mut AsyncApp,
        index: usize,
        next: Control,
    ) -> Result<()> {
        for control in [
            Control::Like(index),
            Control::Dislike(index),
            Control::Reply(index),
            next,
        ] {
            key(window, cx, "tab").await;
            window.update(cx, |music, window, _| {
                assert!(
                    music.player_page.comments.focus[&control].is_focused(window),
                    "Expected Tab to focus {control:?}"
                );
            })?;
        }
        Ok(())
    }

    #[cfg(unix)]
    async fn settle_artwork(window: WindowHandle<Music>, cx: &mut AsyncApp) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            wait_for_presented_frame(window, cx).await;
            if window
                .update(cx, |music, _, _| music.artwork.is_idle())
                .unwrap()
            {
                return;
            }
            assert!(Instant::now() < deadline, "Comment avatars did not settle");
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
        }
    }

    #[cfg(unix)]
    fn capture_panel(music: &Music, window: &gpui::Window, label: &str) {
        let width = f32::from(window.viewport_size().width);
        let image = capture(window, &format!("comments-{label}-{width:.0}"));
        let spacing = super::super::Spacing::for_width(width);
        let sidebar = music.sidebar_width(width);
        let panel = (width - sidebar - spacing.horizontal * 2.) * spacing.side;
        let x = (width - spacing.horizontal - panel).round() as u32;
        let y = (64. + spacing.vertical) as u32;
        image::imageops::crop_imm(&image, x, y, panel.round() as u32, image.height() - 72 - y)
            .to_image()
            .save(
                std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap())
                    .join(format!("comments-panel-{label}-{width:.0}.png")),
            )
            .unwrap();
        println!("COMMENTS_PANEL label={label} width={width} x={x} y={y} panel={panel:.2}");
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires isolated X11 desktop/private D-Bus, yt-dlp and public playback; set YT_MUSIC_NATIVE_TESTS=1"]
    fn native_comments_read_controls_and_playback_cost() -> Result<()> {
        isolate()?;
        let (finished, result) = async_channel::bounded::<Result<()>>(1);
        gpui_platform::application().with_assets(crate::assets::Assets).run(move |cx| {
            crate::assets::load_fonts(cx).unwrap();
            crate::input::init(cx);
            let window = cx.open_window(WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(20.), px(20.)), size(px(1280.), px(800.))))),
                titlebar: Some(TitlebarOptions { title: Some("Music comments integration test".into()), ..Default::default() }),
                focus: false,
                kind: WindowKind::PopUp,
                ..Default::default()
            }, |window, cx| cx.new(|cx| {
                let mut music = Music::new(Startup::Guest, None, window, cx);
                for target in CatalogTarget::ALL { music.catalog_requests.cancel(target); }
                music.library.volume = 0.;
                music.library.video = false;
                music.library.autoplay = false;
                music.player.as_ref().unwrap().set_volume(0.).unwrap();
                music.play_track(serde_json::from_value(serde_json::json!({"id":"dQw4w9WgXcQ", "title":"Never Gonna Give You Up", "artist":"Rick Astley"})).unwrap(), cx);
                music
            })).unwrap();
            cx.spawn(async move |cx| {
                let outcome: Result<()> = async {
                    let deadline = Instant::now() + Duration::from_secs(90);
                    loop {
                        let ready = window.update(cx, |music, _, _| music.position > 0. && music.current_watch().is_some())?;
                        if ready { break; }
                        ensure!(Instant::now() < deadline, "Guest playback/watch did not start");
                        cx.background_executor().timer(Duration::from_millis(50)).await;
                    }
                    for tab in [PlayerTab::UpNext, PlayerTab::Comments, PlayerTab::UpNext, PlayerTab::Comments] {
                        window.update(cx, |music, _, cx| music.select_player_tab(tab, cx))?;
                        let deadline = Instant::now() + Duration::from_secs(30);
                        loop {
                            let ready = window.update(cx, |music, _, _| tab != PlayerTab::Comments || (music.player_page.comments.loaded && music.player_page.comments.pending.is_none()))?;
                            if ready { break; }
                            let error = window.update(cx, |music, _, _| music.player_page.comments.error.clone())?;
                            ensure!(error.is_none(), "Comments failed: {error:?}");
                            ensure!(Instant::now() < deadline, "Comments did not load");
                            cx.background_executor().timer(Duration::from_millis(50)).await;
                        }
                        settle_artwork(window, cx).await;
                        if std::env::var_os("YT_MUSIC_COMMENTS_PROFILE").is_some() {
                            cx.background_executor().timer(Duration::from_secs(3)).await;
                            let output = cx.background_executor().spawn(async {
                                std::process::Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/bin/profile"))
                                    .args([std::process::id().to_string(), "30".into()]).output()
                            }).await?;
                            ensure!(output.status.success(), "CPU sampling failed: {}", String::from_utf8_lossy(&output.stderr));
                            println!("COMMENTS_PROFILE tab={tab:?} {}", String::from_utf8_lossy(&output.stdout));
                        }
                    }
                    let sample = window.update(cx, |music, _, _| {
                        music.player_page.comments.roots.iter().copied()
                            .find(|index| music.player_page.comments.entries[*index].thread.comment.author == "@bdr8823")
                            .unwrap_or(music.player_page.comments.roots[0])
                    })?;
                    for (width, height) in [(1280., 800.), (1920., 1080.)] {
                        window.update(cx, |music, window, cx| {
                            window.resize(size(px(width), px(height)));
                            let state = &music.player_page.comments;
                            let row = state.rows.iter().position(|row| matches!(row, super::Row::Comment(index) if *index == sample)).unwrap();
                            state.list.scroll_to(gpui::ListOffset { item_ix: row, offset_in_item: px(0.) });
                            cx.notify();
                        })?;
                        settle_artwork(window, cx).await;
                        window.update(cx, |music, window, _| capture_panel(music, window, "live"))?;
                        window.update(cx, |music, window, cx| {
                            music.player_page.comments.focus_control(Control::Toggle(sample), window, cx);
                            cx.notify();
                        })?;
                        wait_for_presented_frame(window, cx).await;
                        key(window, cx, "enter").await;
                        window.update(cx, |music, _, _| assert!(music.player_page.comments.entries[sample].replies_open))?;
                        let deadline = Instant::now() + Duration::from_secs(30);
                        loop {
                            let ready = window.update(cx, |music, _, _| !music.player_page.comments.entries[sample].replies.is_empty() && music.player_page.comments.pending.is_none())?;
                            if ready { break; }
                            ensure!(Instant::now() < deadline, "Public replies did not load");
                            cx.background_executor().timer(Duration::from_millis(50)).await;
                        }
                        window.update(cx, |music, _, cx| {
                            let state = &music.player_page.comments;
                            let row = state.rows.iter().position(|row| matches!(row, super::Row::Comment(index) if *index == sample)).unwrap();
                            state.list.scroll_to(gpui::ListOffset { item_ix: row, offset_in_item: px(0.) });
                            cx.notify();
                        })?;
                        settle_artwork(window, cx).await;
                        window.update(cx, |music, window, _| capture_panel(music, window, "replies"))?;
                        window.update(cx, |music, window, cx| { music.player_page.comments.focus_control(Control::Toggle(sample), window, cx); cx.notify(); })?;
                        wait_for_presented_frame(window, cx).await;
                        key(window, cx, "enter").await;
                        window.update(cx, |music, _, cx| {
                            let state = &music.player_page.comments;
                            assert!(!state.entries[sample].replies_open);
                            let row = state.rows.iter().position(|row| matches!(row, super::Row::Comment(index) if *index == sample)).unwrap();
                            state.list.scroll_to(gpui::ListOffset { item_ix: row, offset_in_item: px(0.) });
                            cx.notify();
                        })?;
                    }
                    window.update(cx, |music, _, cx| {
                        music.player_page.comments.list.scroll_to(gpui::ListOffset::default());
                        cx.notify();
                    })?;
                    wait_for_presented_frame(window, cx).await;
                    let position = window.update(cx, |music, _, _| {
                        music.player_page.comments.sort_bounds.get().center()
                    })?;
                    cx.update_window(window.into(), |_, window, cx| {
                        for event in left_click(position) {
                            window.dispatch_event(event, cx);
                        }
                    })?;
                    wait_for_presented_frame(window, cx).await;
                    window.update(cx, |music, window, _| {
                        assert!(matches!(music.overlay_kind(), Some(Overlay::CommentSort)));
                        assert!(music.player_page.comments.sorts[0].selected);
                        assert!(music.player_page.comments.focus[&Control::SortOption(0)].is_focused(window));
                        capture_panel(music, window, "sort");
                    })?;
                    key(window, cx, "escape").await;
                    window.update(cx, |music, window, _| {
                        assert!(music.overlay.is_none() && music.player_open);
                        assert!(music.player_page.comments.focus[&Control::Sort].is_focused(window));
                    })?;
                    key(window, cx, "enter").await;
                    key(window, cx, "down").await;
                    window.update(cx, |music, window, _| {
                        assert!(music.player_page.comments.focus[&Control::SortOption(1)].is_focused(window));
                        assert_eq!(music.library.volume, 0.);
                    })?;
                    key(window, cx, "enter").await;
                    let deadline = Instant::now() + Duration::from_secs(30);
                    loop {
                        let sorted = window.update(cx, |music, _, _| {
                            assert!(music.player_page.comments.error.is_none());
                            music.player_page.comments.pending.is_none() && music.player_page.comments.sorts[1].selected
                        })?;
                        if sorted { break; }
                        ensure!(Instant::now() < deadline, "Newest sort did not complete");
                        cx.background_executor().timer(Duration::from_millis(50)).await;
                    }
                    // Exercise read-only controls against deterministic content without any writes.
                    window.update(cx, |music, window, cx| {
                        music.stop_playback(cx);
                        music.seed_comments_for_render();
                        let state = &mut music.player_page.comments;
                        let original = state.entries[0].thread.comment.text.clone();
                        for (text, width, long) in [
                            ("i".repeat(200), 500., false),
                            ("W".repeat(170), 500., true),
                            ("W".repeat(170), 1000., false),
                            ("one\ntwo\nthree\nfour".into(), 500., false),
                            ("one\ntwo\nthree\nfour\nfive".into(), 500., true),
                            ("é ".repeat(300), 500., true),
                        ] {
                            state.entries[0].thread.comment.text = text;
                            state.measured_width = None;
                            state.measure(px(width), window);
                            assert_eq!(state.entries[0].long, long, "Read more must follow rendered lines at {width}px");
                        }
                        state.entries[0].thread.comment.text = original;
                        state.measured_width = None;
                        let focus = state.handle(Control::Read(0), cx);
                        window.focus(&focus, cx);
                        cx.notify();
                    })?;
                    wait_for_presented_frame(window, cx).await;
                    for (width, height) in [(1280., 800.), (1920., 1080.)] {
                        window.update(cx, |_, window, cx| {
                            window.resize(size(px(width), px(height)));
                            cx.notify();
                        })?;
                        wait_for_presented_frame(window, cx).await;
                        window.update(cx, |music, window, _| {
                            assert!(music.player_page.comments.entries[0].long);
                            capture_panel(music, window, "clamped");
                        })?;
                    }
                    key(window, cx, "enter").await;
                    window.update(cx, |music, _, _| assert!(music.player_page.comments.entries[0].expanded))?;
                    key(window, cx, "enter").await;
                    window.update(cx, |music, _, _| assert!(!music.player_page.comments.entries[0].expanded))?;
                    tab_through_toolbar(window, cx, 0, Control::Toggle(0)).await?;
                    // Prevent the synthetic reply continuation from reaching the real service.
                    window.update(cx, |music, _, _| music.player_page.comments.pending = Some(Pending { id: u64::MAX, load: Load::Replies(0) }))?;
                    key(window, cx, "enter").await;
                    window.update(cx, |music, _, cx| {
                        assert!(music.player_page.comments.entries[0].replies_open);
                        music.comments_loaded(song_text::Event { id: u64::MAX, result: Ok(SongText::Comments(Box::new(crate::comments::parse_page(&serde_json::from_str(include_str!("../../fixtures/comments/replies.json")).unwrap(), None).unwrap()))), session_rejected: false }, cx);
                        // The fixture's next page is deliberately not fetched in this render check.
                        music.player_page.comments.entries[0].thread.replies = None;
                        music.player_page.comments.rebuild(false);
                        cx.notify();
                    })?;
                    wait_for_presented_frame(window, cx).await;
                    window.update(cx, |music, window, _| {
                        assert_eq!(music.player_page.comments.entries[0].replies.len(), 1);
                        capture(window, "comments-expanded-replies");
                    })?;
                    key(window, cx, "enter").await;
                    window.update(cx, |music, _, _| assert!(!music.player_page.comments.entries[0].replies_open))?;
                    window.update(cx, |music, _, cx| {
                        let state = &mut music.player_page.comments;
                        let template = state.entries[0].thread.comment.clone();
                        state.entries = (0..500).map(|index| {
                            let mut comment = template.clone(); comment.id = format!("virtual-{index}");

                            super::Entry { long: false, max_line_width: None, thread: crate::comments::Thread { comment, replies_label: String::new(), replies: None, more_replies: None, children: Vec::new() }, expanded: false, replies_open: false, replies: Vec::new(), depth: 0, error: None }
                        }).collect();
                        state.measured_width = None;
                        state.roots = (0..500).collect();
                        state.continuation = None;
                        state.rebuild(true);
                        state.rendered.clear();
                        cx.notify();
                    })?;
                    wait_for_presented_frame(window, cx).await;
                    window.update(cx, |music, window, cx| {
                        let state = &mut music.player_page.comments;
                        assert!(state.rendered.len() < 25, "Rendered {} of 500 comments", state.rendered.len());
                        state.focus_control(Control::Read(300), window, cx);
                        cx.notify();
                    })?;
                    wait_for_presented_frame(window, cx).await;
                    window.update(cx, |music, window, _| {
                        let state = &music.player_page.comments;
                        assert!(state.focus[&Control::Read(300)].is_focused(window));
                        assert!(state.rendered.contains(&301), "Focused comment must enter the rendered list");
                    })?;
                    tab_through_toolbar(window, cx, 300, Control::Author(301)).await?;
                    window.update(cx, |music, _, _| {
                        assert!(music.player_page.comments.list.logical_scroll_top().item_ix >= 299);
                    })?;
                    println!("COMMENTS_NATIVE read_more=passed replies=passed sort=passed keyboard=passed virtual_500=passed");
                    Ok(())
                }.await;
                let _ = finished.send(outcome).await;
                cx.update(|cx| cx.quit());
            }).detach();
        });
        result
            .recv_blocking()
            .context("Native comments check did not finish")?
    }
}
