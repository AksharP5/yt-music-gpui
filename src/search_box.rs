use crate::{
    app::{
        ColumnWidths, HEADER_HEIGHT, Hinted, KeyboardControl, OneLine, icon, keep_menu_focus,
        left_to_right, whole_play_count, without_play_count,
    },
    auth::{self, Session},
    catalog::{Catalog, CreditRun, Item, Rating, Track},
    input::{InputEvent, SearchInput},
    latest_worker::LatestWorker,
    search::Suggestion,
    theme::Theme,
};
use gpui::{prelude::*, *};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub enum SearchBoxEvent {
    /// The left button went down on a row, so what its click opens can start loading.
    Press(Suggestion),
    Submit(String),
    /// A suggested artist, album or song chosen straight from the dropdown.
    Open(Item),
    Like(Box<Track>),
    Dislike(Box<Track>),
    Menu(Item),
    SessionRejected(Arc<Session>),
    /// A recent search removed from the dropdown, to remove from the account with its token.
    RemoveHistory(String),
    Blur,
    /// The narrow window's field closed, by its back arrow or by losing focus.
    Collapse,
}

/// Looks up a cached thumbnail, requesting it when missing.
pub type ArtworkLookup = Box<dyn Fn(&str, Size<Pixels>, &mut App) -> Option<Arc<RenderImage>>>;
/// Reads the user's current rating of a song.
pub type RatingLookup = Box<dyn Fn(&Track, &App) -> Rating>;
/// Reports where the suggestions dropdown is painted, or `None` when closed.
pub type DropdownBounds = std::rc::Rc<dyn Fn(Option<Bounds<Pixels>>, &mut Window, &mut App)>;

/// The web's search box: 480px wide, with the dropdown joined beneath it.
pub(crate) const WIDTH: f32 = 480.;
pub(crate) const NARROW_BELOW: f32 = 936.;
const HEIGHT: f32 = 42.;
/// Below 524px the web narrows the field to leave this much of the window.
pub(crate) const WINDOW_MARGIN: f32 = 44.;
/// Like the web, a changed query is requested at once, then at most once per 100ms while typing
/// continues.
const THROTTLE: Duration = Duration::from_millis(100);

type SuggestionInput = (String, Option<Arc<Session>>);

struct SuggestionRequest {
    id: u64,
    query: String,
    session: Option<Arc<Session>>,
}

impl SuggestionRequest {
    /// Only the latest request counts, as on the web: its reply may answer a query the user
    /// has since extended, and it stays until the next reply arrives.
    fn matches(&self, id: u64, session: Option<&Arc<Session>>) -> bool {
        self.id == id && same_session(self.session.as_ref(), session)
    }
}

struct SuggestionResult {
    request: SuggestionRequest,
    result: anyhow::Result<Vec<Suggestion>>,
}

// A row and its buttons can stay under the pointer across replies.
// Keep GPUI's pending click only while the same destination occupies that slot.
struct SuggestionRow {
    id: u64,
    rank: usize,
    suggestion: Suggestion,
}

struct HistoryRemoval {
    // A confirmed removal still applies to replies requested before confirmation.
    token: Option<String>,
    query: String,
    // Roll back into the latest results, with their order and removal token.
    restore: Option<SuggestionRow>,
}

pub struct SearchBox {
    input: Entity<SearchInput>,
    session: Option<Arc<Session>>,
    suggestions: Vec<SuggestionRow>,
    last_row_id: u64,
    suggestion_scroll: ScrollHandle,
    /// What the user typed. The field shows it unless a row is selected.
    typed: String,
    /// The query the shown suggestions answer.
    answered: String,
    /// The row reached with the arrow keys, previewed in the field. Enter opens it instead
    /// of the typed text; the pointer only highlights rows, like the web.
    selected: Option<usize>,
    /// The row under the pointer. It and the selected row show their actions.
    hovered: Option<usize>,
    /// Like the web, typing or clicking the field opens the suggestions, and Escape, Tab or
    /// leaving the field closes them, keeping them for the next click.
    open: bool,
    /// The field opened from the narrow window's search button: a back arrow
    /// replaces the search icon, and leaving the field closes it.
    back: bool,
    /// The wide box's search icon, a Tab stop of its own before the field as on the web.
    search_focus: FocusHandle,
    back_focus: FocusHandle,
    clear_focus: FocusHandle,
    artwork: Option<ArtworkLookup>,
    rating: Option<RatingLookup>,
    dropdown_bounds: Option<DropdownBounds>,
    error: Option<String>,
    removed: Vec<HistoryRemoval>,
    theme: Theme,
    jobs: LatestWorker<SuggestionInput>,
    /// When the latest request left.
    requested: Option<Instant>,
    /// The request waiting out the rest of THROTTLE; replacing or dropping it cancels it.
    trailing: Option<Task<()>>,
    _subscriptions: [Subscription; 5],
}

impl EventEmitter<SearchBoxEvent> for SearchBox {}

impl SearchBox {
    pub fn new(draft: Option<&Entity<Self>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Expanding the mini player needs new window listeners, but the same edit history.
        let (input, typed) = if let Some(draft) = draft {
            let draft = draft.read(cx);
            let input = draft.input.clone();
            let typed = draft.typed.clone();
            input.update(cx, |input, cx| input.resume_edit(&typed, cx));
            (input, typed)
        } else {
            (cx.new(SearchInput::new), String::new())
        };
        let focus = input.focus_handle(cx);
        let (jobs, completed) = suggestion_workers(|request| {
            Catalog::with_session(request.session.clone())
                .and_then(|catalog| catalog.suggestions(&request.query))
        });
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(result) = completed.recv().await {
                if view
                    .update_in(cx, |view, window, cx| view.received(result, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let subscription =
            cx.subscribe_in(&input, window, |view, _, event, window, cx| match event {
                InputEvent::Changed => view.changed(window, cx),
                InputEvent::Submit => match view.selected {
                    Some(index) => view.choose(index, cx),
                    None => view.submit(view.input.read(cx).value().to_owned(), cx),
                },
                InputEvent::Blur => {
                    view.close(cx);
                    cx.emit(SearchBoxEvent::Blur);
                }
            });
        let back_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let clear_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let blur = cx.on_blur(&focus, window, Self::blur);
        let back_blur = cx.on_blur(&back_focus, window, Self::blur);
        let clear_blur = cx.on_blur(&clear_focus, window, Self::blur);
        let activation = cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                view.close(cx);
            }
        });
        Self {
            input,
            session: None,
            suggestions: Vec::new(),
            last_row_id: 0,
            suggestion_scroll: ScrollHandle::new(),
            typed,
            answered: String::new(),
            selected: None,
            hovered: None,
            open: false,
            back: false,
            search_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            back_focus,
            clear_focus,
            artwork: None,
            rating: None,
            dropdown_bounds: None,
            error: None,
            removed: Vec::new(),
            theme: Theme::load(),
            jobs,
            requested: None,
            trailing: None,
            _subscriptions: [subscription, blur, back_blur, clear_blur, activation],
        }
    }

    /// Whether the suggestions dropdown shows, including the empty guest tray.
    pub(crate) fn dropdown_open(&self, window: &Window, cx: &App) -> bool {
        self.open
            && self.focus_handle(cx).is_focused(window)
            && (!self.suggestions.is_empty()
                || self.error.is_some()
                || (self.session.is_none() && self.typed.trim().is_empty()))
    }

    /// Whether the user is in the field, choosing what to search for.
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// The suggestion under the pointer.
    pub(crate) fn pointed(&self) -> Option<&Suggestion> {
        let row = self.suggestions.get(self.hovered?)?;
        self.open.then_some(&row.suggestion)
    }

    /// Whether an open suggestions dropdown currently lists an item with `url`.
    pub(crate) fn displays_thumbnail(&self, url: &str) -> bool {
        self.open
            && self.suggestions.iter().any(|row| match &row.suggestion {
                Suggestion::Item(item) => item.thumbnail() == Some(url),
                Suggestion::Query { .. } => false,
            })
    }

    fn blur(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close(cx);
        // Tiling can deactivate the window without moving focus out of Search.
        if self.back && !self.has_focus(window, cx) {
            cx.emit(SearchBoxEvent::Collapse);
        }
    }

    /// Whether the field or its Back or Clear button has focus.
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle(cx).is_focused(window)
            || self.back_focus.is_focused(window)
            || self.clear_focus.is_focused(window)
    }

    pub fn set_back(&mut self, back: bool, cx: &mut Context<Self>) {
        self.back = back;
        cx.notify();
    }

    pub fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.invalidate(cx);
        self.open = false;
        if self.input.read(cx).value() != query {
            let shown = query.clone();
            self.input
                .update(cx, |input, cx| input.set_value(shown, cx));
        }
        self.typed = query;
    }

    /// Focus the field and show its suggestions, as the web's `/` shortcut does.
    /// An empty field asks again each time, for the account's latest searches.
    pub fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle(cx), cx);
        if self.open {
            return;
        }
        self.open = true;
        if self.answered != self.typed.trim() || self.typed.trim().is_empty() {
            self.request_suggestions(window, cx);
        }
        cx.notify();
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn show_suggestions(&mut self, queries: &[&str], cx: &mut Context<Self>) {
        self.show_test_suggestions(
            queries
                .iter()
                .map(|query| Suggestion::Query {
                    query: (*query).into(),
                    label: (*query).into(),
                    bold: Vec::new(),
                    history: false,
                    remove: None,
                })
                .collect(),
            cx,
        );
    }

    /// Recent searches as an account's dropdown lists them, each with its removal token.
    #[cfg(all(test, unix))]
    pub(crate) fn show_history(&mut self, entries: &[(&str, &str)], cx: &mut Context<Self>) {
        self.show_test_suggestions(
            entries
                .iter()
                .map(|(query, token)| Suggestion::Query {
                    query: (*query).into(),
                    label: (*query).into(),
                    bold: Vec::new(),
                    history: true,
                    remove: Some((*token).into()),
                })
                .collect(),
            cx,
        );
    }

    #[cfg(all(test, unix))]
    pub(crate) fn shown_queries(&self) -> Vec<&str> {
        self.suggestions
            .iter()
            .filter_map(|row| match &row.suggestion {
                Suggestion::Query { query, .. } => Some(query.as_str()),
                Suggestion::Item(_) => None,
            })
            .collect()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn show_items(&mut self, items: Vec<Item>, cx: &mut Context<Self>) {
        self.show_test_suggestions(items.into_iter().map(Suggestion::Item).collect(), cx);
    }

    #[cfg(all(test, unix))]
    fn show_test_suggestions(&mut self, suggestions: Vec<Suggestion>, cx: &mut Context<Self>) {
        self.replace_suggestions(suggestions, cx);
        self.answered = self.typed.trim().to_owned();
        self.open = true;
        cx.notify();
    }

    #[cfg(all(test, unix))]
    pub(crate) fn value<'a>(&self, cx: &'a App) -> &'a str {
        self.input.read(cx).value()
    }

    pub fn set_artwork(&mut self, lookup: ArtworkLookup) {
        self.artwork = Some(lookup);
    }

    pub fn set_rating(&mut self, lookup: RatingLookup) {
        self.rating = Some(lookup);
    }

    pub fn set_dropdown_bounds(&mut self, observer: DropdownBounds) {
        self.dropdown_bounds = Some(observer);
    }

    pub fn set_session(&mut self, session: Option<Arc<Session>>, cx: &mut Context<Self>) {
        if same_session(self.session.as_ref(), session.as_ref()) {
            return;
        }
        self.session = session;
        self.removed.clear();
        self.invalidate(cx);
    }

    /// Asks again for the suggestions of an open box owned by the verified previous session,
    /// whose own answer was refused or goes with it.
    pub(crate) fn renew_session(
        &mut self,
        previous: Option<&Arc<Session>>,
        next: Arc<Session>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let retry = self.open
            && previous.is_some_and(|previous| {
                same_session(self.session.as_ref(), Some(previous)) && !Arc::ptr_eq(previous, &next)
            });
        self.set_session(Some(next), cx);
        if let Some(window) = window
            && retry
            && self.focus_handle(cx).is_focused(window)
        {
            self.request_suggestions(window, cx);
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn intercept_requests(
        &mut self,
    ) -> impl Fn() -> Option<(String, Option<Arc<Session>>)> + 'static + use<> {
        let requests = self.jobs.intercept();
        move || requests.try_recv().ok().map(|(_, input)| input)
    }

    /// Compose `text` at the caret, as an IME does before the user commits it.
    #[cfg(all(test, unix))]
    pub(crate) fn compose(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        use gpui::EntityInputHandler;
        self.input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(None, text, None, window, cx)
        });
    }

    #[cfg(all(test, unix))]
    pub(crate) fn repeat_suggestions(
        &mut self,
        (query, session): SuggestionInput,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.received(
            SuggestionResult {
                request: SuggestionRequest {
                    id: self.jobs.generation(),
                    query,
                    session,
                },
                result: Ok(self
                    .suggestions
                    .iter()
                    .map(|row| row.suggestion.clone())
                    .collect()),
            },
            window,
            cx,
        );
    }

    #[cfg(all(test, unix))]
    pub(crate) fn fail_suggestions(
        &mut self,
        session: Option<Arc<Session>>,
        error: impl Into<anyhow::Error>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.received(
            SuggestionResult {
                request: SuggestionRequest {
                    id: self.jobs.generation(),
                    query: self.typed.trim().to_owned(),
                    session,
                },
                result: Err(error.into()),
            },
            window,
            cx,
        );
    }

    /// Drop pending requests so no reply for an older query can arrive.
    fn cancel_requests(&mut self) {
        self.jobs.invalidate();
        self.trailing = None;
    }

    fn invalidate(&mut self, cx: &mut Context<Self>) {
        self.cancel_requests();
        self.clear_suggestions(cx);
        cx.notify();
    }

    fn clear_suggestions(&mut self, cx: &mut Context<Self>) {
        if !self.suggestions.is_empty() || self.error.is_some() {
            self.suggestion_scroll = ScrollHandle::new();
        }
        self.replace_suggestions(Vec::new(), cx);
        self.answered.clear();
        self.error = None;
    }

    /// Close the suggestions and put the typed text back, keeping the suggestions.
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        self.cancel_requests();
        self.open = false;
        self.hovered = None;
        self.select(None, cx);
        cx.notify();
    }

    /// Mark a row and preview its query in the field, or restore the typed text.
    fn select(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let previewing = self.selected.is_some();
        self.selected = index;
        let shown = match index
            .and_then(|index| self.suggestions.get(index))
            .map(|row| &row.suggestion)
        {
            Some(Suggestion::Query { query, .. }) => Some(query),
            // With no preview to undo the field already shows what the user typed, including
            // text an IME is still composing, which sends no change for `typed` to follow.
            _ => previewing.then_some(&self.typed),
        };
        if let Some(shown) = shown
            && self.input.read(cx).value() != shown
        {
            let shown = shown.clone();
            self.input
                .update(cx, |input, cx| input.set_value(shown, cx));
        }
        if let Some(index) = index {
            self.suggestion_scroll.scroll_to_item(index);
        }
    }

    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.typed = self.input.read(cx).value().to_owned();
        self.selected = None;
        self.error = None;
        self.open = true;
        // Earlier suggestions stay until the new ones arrive, as on the web.
        if self.typed.trim().is_empty() {
            self.cancel_requests();
            self.clear_suggestions(cx);
        }
        cx.notify();
        self.request_suggestions(window, cx);
    }

    fn request_suggestions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_request() {
            return;
        }
        let wait = self.requested.map_or(Duration::ZERO, |requested| {
            THROTTLE.saturating_sub(requested.elapsed())
        });
        if wait.is_zero() {
            self.trailing = None;
            self.send_request(window, cx);
            return;
        }
        // Later keystrokes in the same window replace this task, so it sends the newest text.
        self.trailing = Some(cx.spawn_in(window, async move |view, cx| {
            cx.background_executor().timer(wait).await;
            let _ = view.update_in(cx, |view, window, cx| view.send_request(window, cx));
        }));
    }

    /// An empty field asks only for an account's recent searches; a guest has none.
    fn can_request(&self) -> bool {
        !self.typed.trim().is_empty() || self.session.is_some()
    }

    fn send_request(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.can_request() || !self.focus_handle(cx).is_focused(window) {
            return;
        }
        let query = self.typed.trim();
        // A new request supersedes the older ones: workers skip them if still queued, and
        // their replies are dropped.
        self.removed.retain(|removal| removal.token.is_some());
        self.requested = Some(Instant::now());
        if self
            .jobs
            .submit((query.to_owned(), self.session.clone()))
            .is_none()
        {
            self.suggestions_failed("The search suggestions connection stopped".into(), cx);
            cx.notify();
        }
    }

    fn suggestions_failed(&mut self, message: String, cx: &mut Context<Self>) {
        // A previous query's rows can be previewed while waiting, but not after failure.
        if self.answered != self.typed.trim() {
            self.clear_suggestions(cx);
        }
        self.error = (!crate::app::is_offline(&message)).then_some(message);
    }

    fn replace_suggestions(&mut self, suggestions: Vec<Suggestion>, cx: &mut Context<Self>) {
        let mut rows = Vec::with_capacity(suggestions.len());
        let mut selected = None;
        let mut hovered = None;
        for removal in &mut self.removed {
            removal.restore = None;
        }
        for (rank, suggestion) in suggestions.into_iter().enumerate() {
            let hidden = match &suggestion {
                Suggestion::Query {
                    query,
                    history: true,
                    ..
                } => self
                    .removed
                    .iter_mut()
                    .find(|removal| removal.query == *query),
                _ => None,
            };
            let index = rows.len();
            let id = if hidden.is_none()
                && let Some(old) = self.suggestions.get(index)
                && old.suggestion.same_destination(&suggestion)
            {
                if self.selected == Some(index) {
                    selected = Some(index);
                }
                if self.hovered == Some(index) {
                    hovered = Some(index);
                }
                old.id
            } else {
                self.last_row_id += 1;
                self.last_row_id
            };
            let row = SuggestionRow {
                id,
                rank,
                suggestion,
            };
            if let Some(removal) = hidden {
                if removal.token.is_some() {
                    removal.restore = Some(row);
                }
            } else {
                rows.push(row);
            }
        }
        self.suggestions = rows;
        self.hovered = hovered;
        self.select(selected, cx);
    }

    fn received(&mut self, result: SuggestionResult, window: &Window, cx: &mut Context<Self>) {
        if !result
            .request
            .matches(self.jobs.generation(), self.session.as_ref())
            || !self.focus_handle(cx).is_focused(window)
        {
            return;
        }
        match result.result {
            Ok(suggestions) => {
                self.replace_suggestions(suggestions, cx);
                self.answered = result.request.query;
                self.error = None;
            }
            Err(error) => {
                if auth::session_was_rejected(&error)
                    && let Some(session) = result.request.session
                {
                    cx.emit(SearchBoxEvent::SessionRejected(session));
                }
                // Missing recent searches leave the box closed, as having none does.
                if !result.request.query.is_empty() && result.request.query == self.typed.trim() {
                    self.suggestions_failed(format!("{error:#}"), cx);
                }
            }
        }
        cx.notify();
    }

    fn submit(&mut self, query: String, cx: &mut Context<Self>) {
        let query = query.trim().to_owned();
        if query.is_empty() {
            return;
        }
        self.set_query(query.clone(), cx);
        cx.emit(SearchBoxEvent::Submit(query));
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.suggestions.get(index) else {
            return;
        };
        match &row.suggestion {
            Suggestion::Query { query, .. } => self.submit(query.clone(), cx),
            Suggestion::Item(item) => {
                let item = item.clone();
                if matches!(item, Item::Track(_)) {
                    self.close(cx);
                } else {
                    self.set_query(String::new(), cx);
                }
                cx.emit(SearchBoxEvent::Open(item));
            }
        }
    }

    /// Take a recent search out of the dropdown at once, as the web does, and ask the
    /// account to forget it.
    fn remove_history(&mut self, token: String, cx: &mut Context<Self>) {
        // A reply can replace the rows between the press and the release.
        let Some((index, query)) = self
            .suggestions
            .iter()
            .enumerate()
            .find_map(|(index, row)| match &row.suggestion {
                Suggestion::Query {
                    query,
                    remove: Some(shown),
                    ..
                } if *shown == token => Some((index, query.clone())),
                _ => None,
            })
        else {
            return;
        };
        self.removed.push(HistoryRemoval {
            token: Some(token.clone()),
            query,
            restore: Some(self.suggestions.remove(index)),
        });
        self.hovered = None;
        self.select(None, cx);
        cx.emit(SearchBoxEvent::RemoveHistory(token));
        cx.notify();
    }

    pub fn settle_history_removal(&mut self, token: &str, removed: bool, cx: &mut Context<Self>) {
        let Some(at) = self
            .removed
            .iter()
            .position(|r| r.token.as_deref() == Some(token))
        else {
            return;
        };
        if removed {
            self.removed[at].token = None;
            self.removed[at].restore = None;
            return;
        }
        let Some(row) = self.removed.remove(at).restore else {
            return;
        };
        let index = self
            .suggestions
            .partition_point(|item| item.rank < row.rank);
        self.suggestions.insert(index, row);
        self.hovered = None;
        self.select(None, cx);
        cx.notify();
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_query(String::new(), cx);
        self.activate(window, cx);
    }

    fn suggestion_row(
        &mut self,
        index: usize,
        large: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = self.theme;
        let hovered = self.hovered == Some(index);
        let actions = hovered || self.selected == Some(index);
        let id = self.suggestions[index].id;
        let row = div()
            .id(("suggestion", id))
            .role(Role::ListBoxOption)
            .aria_selected(self.selected == Some(index))
            .w_full()
            .flex()
            .items_center()
            .text_size(px(14.))
            .line_height(px(20.))
            .relative()
            .when(self.selected == Some(index), |row| {
                row.bg(gpui::white().opacity(0.1)).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(2.))
                        .bg(rgb(0x3ea6ff)),
                )
            })
            .hover(|row| row.bg(gpui::white().opacity(0.1)))
            .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                if *hovered {
                    view.hovered = Some(index);
                } else if view.hovered == Some(index) {
                    view.hovered = None;
                }
                cx.notify();
            }))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, _, cx| {
                    if let Some(pressed) = view.suggestions.get(index).filter(|row| row.id == id) {
                        cx.emit(SearchBoxEvent::Press(pressed.suggestion.clone()));
                    }
                }),
            )
            // Like the web, a row opens on release.
            .on_click(cx.listener(move |view, _, _, cx| {
                cx.stop_propagation();
                // A reply may have arrived since the last painted frame.
                if view.suggestions.get(index).is_some_and(|row| row.id == id) {
                    view.choose(index, cx);
                }
            }));
        match &self.suggestions[index].suggestion {
            Suggestion::Query {
                label,
                bold,
                history,
                remove,
                ..
            } => {
                let remove = remove.clone();
                let dim = gpui::white().opacity(0.5);
                let text =
                    StyledText::new(label.clone()).with_highlights(bold.iter().map(|range| {
                        (
                            range.clone(),
                            HighlightStyle {
                                font_weight: Some(FontWeight::MEDIUM),
                                ..Default::default()
                            },
                        )
                    }));
                row.h(px(48.))
                    .aria_label(label.clone())
                    .child(
                        div()
                            .w(px(50.))
                            .flex_shrink_0()
                            .flex()
                            .justify_center()
                            .child(
                                svg()
                                    .path(if *history { "history" } else { "search" })
                                    .size(px(18.))
                                    .text_color(dim),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pl(px(5.))
                            .pr(px(16.))
                            .one_line()
                            .text_color(dim)
                            .child(text),
                    )
                    .when_some(remove, |row, token| {
                        row.pr(px(12.)).child(
                            // A press belongs to its search, even if another takes the row.
                            row_action(
                                SharedString::from(format!("suggestion-remove-{token}")),
                                "close",
                                "Remove",
                            )
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    cx.stop_propagation();
                                    view.remove_history(token.clone(), cx);
                                },
                            )),
                        )
                    })
            }
            Suggestion::Item(item) => {
                let title = item.title().to_owned();
                let explicit = match item {
                    Item::Track(track) => track.details.explicit,
                    Item::Collection(collection) => collection.details.explicit,
                    Item::Navigation(_) => false,
                };
                let columns = match item {
                    Item::Track(track) => track.details.byline_columns.clone().or_else(|| {
                        let credits = track.details.credits.as_ref()?;
                        Some(Box::new([credits.visible().cloned().collect()]) as Box<[_]>)
                    }),
                    Item::Collection(collection)
                        if !collection.details.subtitle_runs.is_empty() =>
                    {
                        Some(Box::new([collection.details.subtitle_runs.clone()]) as Box<[_]>)
                    }
                    _ => None,
                };
                let subtitle = match item {
                    Item::Track(track) => track
                        .details
                        .byline
                        .clone()
                        .unwrap_or_else(|| track.artist.clone()),
                    _ => item.subtitle().to_owned(),
                };
                let round =
                    matches!(item, Item::Collection(collection) if collection.id.starts_with("UC"));
                let playable = !round && !matches!(item, Item::Navigation(_));
                let edge = 32.;
                // A video's 16:9 still sits inside the square, as on the web.
                let wide = matches!(item, Item::Track(track) if track.details.wide_thumbnail);
                let height = if wide { edge * 9. / 16. } else { edge };
                let radius = match (round, wide) {
                    (true, _) => edge / 2.,
                    (false, true) => 0.,
                    (false, false) => 4.,
                };
                let image = match (item.thumbnail().map(str::to_owned), &self.artwork) {
                    (Some(url), Some(lookup)) => lookup(&url, size(px(edge), px(height)), cx),
                    _ => None,
                };
                let thumbnail = div()
                    .relative()
                    .size(px(edge))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(match image {
                        Some(image) => img(image)
                            .w(px(edge))
                            .h(px(height))
                            .rounded(px(radius))
                            .object_fit(ObjectFit::Cover)
                            .into_any_element(),
                        None => div()
                            .size_full()
                            .rounded(px(radius))
                            .bg(theme.raised)
                            .into_any_element(),
                    })
                    .when(hovered && playable, |thumbnail| {
                        thumbnail.child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(2.))
                                .bg(rgba(0x000000cc))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(svg().path("play").size(px(24.)).text_color(theme.text)),
                        )
                    });
                let text_size = if large { 16. } else { 14. };
                let byline = columns.map(|columns| self.byline(&columns, text_size, window, cx));
                row.h(px(56.))
                    .aria_label(title.clone())
                    .pl(px(12.))
                    // The web's hidden menu keeps its 16px margin inside the row's 12px.
                    .pr(px(if actions { 12. } else { 28. }))
                    .gap(px(16.))
                    .child(thumbnail)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .text_size(px(text_size))
                            .line_height(relative(1.2))
                            .gap(px(3.))
                            .child(
                                div()
                                    .one_line()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(left_to_right(title)),
                            )
                            .child({
                                let muted = gpui::white().opacity(0.7);
                                div().min_w_0().text_color(muted).map(|line| {
                                    if explicit {
                                        line.flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .child(icon("explicit", 16., muted).flex_shrink_0())
                                            .map(|line| match byline {
                                                Some(byline) => line.child(byline),
                                                None => line.child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .one_line()
                                                        .child(left_to_right(subtitle.clone())),
                                                ),
                                            })
                                    } else {
                                        match byline {
                                            Some(byline) => line.child(byline),
                                            None => line
                                                .one_line()
                                                .child(left_to_right(subtitle.clone())),
                                        }
                                    }
                                })
                            }),
                    )
                    .when(actions, |row| {
                        row.child(self.row_actions(index, item.clone(), cx))
                    })
            }
        }
    }

    fn byline(
        &self,
        columns: &[Vec<CreditRun>],
        size: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (line, widths) = self.byline_columns(columns, size, window, cx);
        let Some(uncounted) = without_play_count(columns) else {
            return line.into_any_element();
        };
        let (uncounted, _) = self.byline_columns(&uncounted, size, window, cx);
        whole_play_count(line, uncounted, widths, px(size * 1.2)).into_any_element()
    }

    /// Like the web, a song's byline keeps each column apart: a column that runs
    /// out of room ellipsizes on its own, past its share of the line. Its artist
    /// and album open their pages.
    fn byline_columns(
        &self,
        columns: &[Vec<CreditRun>],
        size: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (Div, ColumnWidths) {
        let font = crate::assets::roboto();
        let measure = |text: &str| {
            let text = left_to_right(text.to_owned());
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                ..Default::default()
            };
            window
                .text_system()
                .shape_line(text, px(size), &[run], None)
                .width
        };
        let separator = "•";
        let separator_width = measure(separator).ceil() + px(4.);
        let mut position = 0_usize;
        let mut widths = ColumnWidths::default();
        let mut line = div().flex_1().min_w_0().flex();
        for (index, runs) in columns.iter().enumerate() {
            let separated = index > 0;
            let mut width: Pixels = runs.iter().map(|run| measure(run.label()).ceil()).sum();
            if separated {
                width += separator_width;
                widths.fixed += px(4.);
            }
            widths.columns.push(width);
            let mut column = div()
                .flex()
                .flex_1()
                .min_w_0()
                .max_w(width)
                .overflow_hidden()
                .when(separated, |column| {
                    column
                        .ml(px(4.))
                        .child(div().flex_shrink_0().mr(px(4.)).child(separator))
                });
            for (order, run) in runs.iter().enumerate() {
                let span = div()
                    .id(("suggestion-byline", position))
                    .map(|span| {
                        if order + 1 == runs.len() {
                            span.min_w_0().one_line()
                        } else {
                            span.flex_shrink_0()
                        }
                    })
                    .child(left_to_right(run.label().to_owned()));
                position += 1;
                column = column.child(match run.link().cloned() {
                    Some(link) => {
                        let item = Item::from(link);
                        let pressed = Suggestion::Item(item.clone());
                        span.cursor_pointer()
                            .hover(|span| span.underline())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(SearchBoxEvent::Press(pressed.clone()));
                                }),
                            )
                            .on_click(cx.listener(move |view, _, _, cx| {
                                cx.stop_propagation();
                                view.set_query(String::new(), cx);
                                cx.emit(SearchBoxEvent::Open(item.clone()));
                            }))
                    }
                    None => span,
                });
            }
            line = line.child(column);
        }
        (line, widths)
    }

    /// The web's row actions: Like and Dislike for songs and videos, then a menu.
    fn row_actions(&self, index: usize, item: Item, cx: &mut Context<Self>) -> Div {
        let action = |id: &'static str, icon, label| row_action((id, index), icon, label);
        let rated = match (&item, &self.rating) {
            (Item::Track(track), Some(rating)) => Some((track.clone(), rating(track, cx))),
            _ => None,
        };
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(16.))
            .when_some(rated, |actions, (track, rating)| {
                let disliked = track.clone();
                let like = if rating == Rating::Like {
                    "thumb-up-filled"
                } else {
                    "thumb-up"
                };
                let dislike = if rating == Rating::Dislike {
                    "thumb-down-filled"
                } else {
                    "thumb-down"
                };
                actions.child(
                    div()
                        .flex()
                        .gap(px(2.))
                        .child(
                            action("suggestion-like", like, "Like")
                                .aria_toggled((rating == Rating::Like).into())
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(SearchBoxEvent::Like(Box::new(track.as_ref().clone())));
                                    cx.notify();
                                })),
                        )
                        .child(
                            action("suggestion-dislike", dislike, "Dislike")
                                .aria_toggled((rating == Rating::Dislike).into())
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(SearchBoxEvent::Dislike(Box::new(
                                        disliked.as_ref().clone(),
                                    )));
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                action("suggestion-menu", "more", "More options").on_click(cx.listener(
                    move |_, _, _, cx| {
                        cx.stop_propagation();
                        cx.emit(SearchBoxEvent::Menu(item.clone()));
                    },
                )),
            )
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape"
            && !event.keystroke.modifiers.modified()
            && self.clear_focus.is_focused(window)
        {
            self.close(cx);
            cx.emit(SearchBoxEvent::Blur);
            cx.stop_propagation();
            return;
        }
        let rows = self.suggestions.len();
        if !self.open
            || rows == 0
            || event.keystroke.modifiers.modified()
            || !self.focus_handle(cx).is_focused(window)
        {
            return;
        }
        // The typed text sits between the last row and the first, as on the web.
        let index = match (event.keystroke.key.as_str(), self.selected) {
            ("down", None) => Some(0),
            ("down", Some(index)) => Some(index + 1).filter(|next| *next < rows),
            ("up", None) => Some(rows - 1),
            ("up", Some(index)) => index.checked_sub(1),
            _ => return,
        };
        self.select(index, cx);
        cx.stop_propagation();
        cx.notify();
    }
}

impl Focusable for SearchBox {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for SearchBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let viewport = window.viewport_size().width;
        // Below 936px this field only renders in the left header overlay, where
        // the web keeps its dark fill, hides the search icon until focused, and
        // shows a back button while focused.
        let narrow = viewport < px(NARROW_BELOW);
        // Song, video and collection rows use 16px text from the web's 1364px breakpoint.
        let large = viewport >= px(1364.);
        let open = self.dropdown_open(window, cx);
        let focused = self.has_focus(window, cx);
        let empty = self.input.read(cx).value().is_empty();
        let show_back = narrow && (self.back || focused);
        let dark = narrow || (focused && self.open);
        if empty {
            let placeholder = gpui::white().opacity(if focused && !dark { 1. } else { 0.5 });
            self.input
                .update(cx, |input, _| input.set_placeholder_color(placeholder));
        }
        let edge = gpui::white().opacity(0.15);
        // The web brightens the icons while the box or its search button has focus, or on
        // hover once it holds a query.
        let bright = focused || self.search_focus.is_focused(window);
        let icon = |icon: Svg| {
            icon.text_color(gpui::white().opacity(if bright { 1. } else { 0.5 }))
                .when(!empty, |icon| {
                    icon.group_hover("search-box", |style| style.text_color(gpui::white()))
                })
        };
        let mut view = div()
            .id("search-box")
            .group("search-box")
            .relative()
            .w(px(WIDTH.min(f32::from(viewport) - WINDOW_MARGIN)))
            .min_w_0()
            .h(px(HEIGHT))
            .pl(px(16.))
            .pr(px(9.))
            .rounded(px(8.))
            .when(open, |view| view.rounded_b_none())
            .bg(if dark { rgb(0x030303).into() } else { edge })
            .border_1()
            .border_color(if dark { edge } else { rgb(0x484848).into() })
            .flex()
            .items_center()
            .gap(px(16.))
            .when(cfg!(target_os = "macos"), |view| {
                view.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            })
            .on_key_down(cx.listener(Self::key_down))
            .on_click(cx.listener(|view, _, window, cx| view.activate(window, cx)))
            .when(!narrow, |view| {
                // The web's 32px "Initiate search" button: it searches for the typed
                // text, or with none, moves to the field.
                view.child(
                    div()
                        .id("search-button")
                        .role(Role::Button)
                        .aria_label("Search")
                        .track_focus(&self.search_focus)
                        .size(px(32.))
                        .mx(px(-6.))
                        .flex_shrink_0()
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .focus_visible(|button| button.bg(gpui::white().opacity(0.1)))
                        .child(icon(svg().path("search").size(px(18.))))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|view, _, window, cx| {
                            cx.stop_propagation();
                            let query = view.input.read(cx).value().to_owned();
                            if query.trim().is_empty() {
                                view.activate(window, cx);
                            } else {
                                view.submit(query, cx);
                            }
                        })),
                )
            })
            .when(show_back, |view| {
                // The web's 32px back button sits 11px in, with the text at 53px.
                view.pl(px(10.)).child(
                    div()
                        .id("search-back")
                        .track_focus(&self.back_focus)
                        .role(Role::Button)
                        .icon_keyboard_control()
                        .size(px(32.))
                        .mr(px(-5.))
                        .flex_shrink_0()
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .aria_label("Back")
                        .child(
                            svg()
                                .path("arrow-back")
                                .size(px(18.))
                                .text_color(gpui::white()),
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|view, _, _, cx| {
                            cx.stop_propagation();
                            if view.back {
                                cx.emit(SearchBoxEvent::Collapse);
                            } else {
                                view.close(cx);
                                cx.emit(SearchBoxEvent::Blur);
                            }
                        })),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pt(px(2.))
                    .child(self.input.clone()),
            )
            .when(!empty, |view| {
                view.child(
                    div()
                        .id("search-clear")
                        .role(Role::Button)
                        .track_focus(&self.clear_focus)
                        .size(px(32.))
                        .flex_shrink_0()
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|button| button.bg(gpui::white().opacity(0.1)))
                        .focus_visible(|button| button.bg(gpui::white().opacity(0.1)))
                        .hint("Clear", theme)
                        .child(icon(svg().path("close").size(px(18.))))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|view, _, window, cx| {
                            cx.stop_propagation();
                            view.clear(window, cx);
                        })),
                )
            });
        if open {
            let rows = (0..self.suggestions.len())
                .map(|index| self.suggestion_row(index, large, window, cx))
                .collect::<Vec<_>>();
            let height = (window.viewport_size().height - px(HEADER_HEIGHT)).max(px(0.));
            keep_menu_focus(window, &self.suggestion_scroll, height, || self.selected);
            let dropdown = div()
                .id("search-suggestions")
                .role(Role::ListBox)
                .aria_label("Suggestions")
                .max_h(height)
                .overflow_y_scroll()
                .track_scroll(&self.suggestion_scroll)
                .py(px(8.))
                .rounded_b(px(8.))
                .bg(rgb(0x030303))
                .border_1()
                .border_color(edge)
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(rows)
                .when_some(self.error.clone(), |dropdown, error| {
                    dropdown.child(
                        div()
                            .p(px(12.))
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child(error),
                    )
                });
            let container = div()
                .absolute()
                .top(px(HEIGHT - 3.))
                .left(px(-1.))
                .right(px(-1.))
                .when_some(self.dropdown_bounds.clone(), |wrapper, observer| {
                    wrapper.on_children_prepainted(move |bounds, window, cx| {
                        observer(bounds.first().copied(), window, cx);
                    })
                })
                .child(dropdown);
            view = view.child(deferred(container).with_priority(1));
        } else if let Some(observer) = &self.dropdown_bounds {
            observer(None, window, cx);
        }
        view
    }
}

/// A round icon button at the end of a dropdown row. Pressing it leaves the row alone.
fn row_action(id: impl Into<ElementId>, icon: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .size(px(36.))
        .flex_shrink_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|button| button.bg(gpui::white().opacity(0.1)))
        .child(svg().path(icon).size(px(24.)).text_color(rgb(0xf1f1f1)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn suggestion_workers(
    lookup: impl Fn(&SuggestionRequest) -> anyhow::Result<Vec<Suggestion>> + Clone + Send + 'static,
) -> (
    LatestWorker<SuggestionInput>,
    async_channel::Receiver<SuggestionResult>,
) {
    // Keep one pending query and allow a new query to bypass a slow obsolete read.
    let jobs = LatestWorker::new();
    let (results, completed) = async_channel::unbounded();
    for name in ["search-suggestions", "search-suggestions-spare"] {
        let lookup = lookup.clone();
        jobs.register(name, results.clone(), move || {
            move |id, (query, session)| {
                let request = SuggestionRequest { id, query, session };
                let result = lookup(&request);
                SuggestionResult { request, result }
            }
        });
    }
    (jobs, completed)
}

fn same_session(left: Option<&Arc<Session>>, right: Option<&Arc<Session>>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{Session, SuggestionRequest, suggestion_workers};
    use serde_json::json;
    use std::{
        sync::{Arc, mpsc},
        time::Duration,
    };

    #[test]
    fn suggestions_for_the_latest_query_bypass_a_slow_old_request() {
        let (started, old_started) = mpsc::channel();
        let (release, old_release) = async_channel::bounded::<()>(1);
        let (jobs, completed) = suggestion_workers(move |request| {
            if request.query == "older query" {
                started.send(()).unwrap();
                let _ = old_release.recv_blocking();
            }
            Ok(Vec::new())
        });
        let (observed, results) = mpsc::channel();
        let forward = std::thread::spawn(move || {
            while let Ok(result) = completed.recv_blocking() {
                if observed.send(result).is_err() {
                    break;
                }
            }
        });
        let timeout = Duration::from_secs(3);
        jobs.submit(("older query".into(), None)).unwrap();
        old_started.recv_timeout(timeout).unwrap();
        jobs.submit(("new query".into(), None)).unwrap();
        let latest = results.recv_timeout(timeout);
        drop(release);
        drop(jobs);
        let latest = latest.unwrap();
        assert_eq!(latest.request.query, "new query");
        assert!(latest.result.is_ok());
        assert!(matches!(
            results.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        forward.join().unwrap();
    }

    #[test]
    fn suggestions_require_the_latest_request_and_account() {
        let session: Session = serde_json::from_value(json!({
            "cookie":"SAPISID=synthetic","playback_cookie":"# Netscape HTTP Cookie File\n",
            "authuser":"0","delegated_session_id":null,"data_sync_id":"user||","client_version":"test"
        })).unwrap();
        let session = Arc::new(session);
        let request = SuggestionRequest {
            id: 7,
            query: "a song".into(),
            session: Some(session.clone()),
        };
        assert!(request.matches(7, Some(&session)));
        assert!(!request.matches(8, Some(&session)));
        assert!(!request.matches(7, None));
        let restored = Arc::new((*session).clone());
        assert!(!request.matches(7, Some(&restored)));
        let guest = SuggestionRequest {
            id: 1,
            query: "a song".into(),
            session: None,
        };
        assert!(guest.matches(1, None));
        assert!(!guest.matches(1, Some(&session)));
    }
}
