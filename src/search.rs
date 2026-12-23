use crate::{
    auth::{RejectedSession, session_was_rejected},
    catalog::{
        Catalog, Continuation, Item, Page, SUGGESTIONS_ENDPOINT, entries, external_url,
        guest_visitor, page_visitor, parse_item, parse_page,
    },
};
use anyhow::{Context, Result, ensure};
use reqwest::header::HeaderValue;
use serde_json::{Value, json};
use std::ops::Range;
use std::sync::OnceLock;

pub(crate) type SearchChips = OnceLock<Result<Vec<FilterChip>, RejectedSession>>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchFilter {
    #[default]
    All,
    Songs,
    Videos,
    Albums,
    Artists,
    Playlists,
    Podcasts,
    Episodes,
    CommunityPlaylists,
    FeaturedPlaylists,
    Profiles,
}

impl SearchFilter {
    pub const ALL: [Self; 8] = [
        Self::All,
        Self::Songs,
        Self::Videos,
        Self::Albums,
        Self::Artists,
        Self::Playlists,
        Self::Podcasts,
        Self::Episodes,
    ];

    /// Catalog categories, used when a response names none of its own.
    pub const CATALOG: [Self; 10] = [
        Self::All,
        Self::Songs,
        Self::Videos,
        Self::Albums,
        Self::Artists,
        Self::CommunityPlaylists,
        Self::FeaturedPlaylists,
        Self::Episodes,
        Self::Profiles,
        Self::Podcasts,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Songs => "Songs",
            Self::Videos => "Videos",
            Self::Albums => "Albums",
            Self::Artists => "Artists",
            Self::Playlists => "Playlists",
            Self::Podcasts => "Podcasts",
            Self::Episodes => "Episodes",
            Self::CommunityPlaylists => "Community playlists",
            Self::FeaturedPlaylists => "Featured playlists",
            Self::Profiles => "Profiles",
        }
    }

    fn param(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Songs => Some("II"),
            Self::Videos => Some("IQ"),
            Self::Albums => Some("IY"),
            Self::Artists => Some("Ig"),
            Self::Playlists => Some("Io"),
            Self::Podcasts => Some("JQ"),
            Self::Episodes => Some("JI"),
            Self::Profiles => Some("JY"),
            Self::CommunityPlaylists | Self::FeaturedPlaylists => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchScope {
    #[default]
    Catalog,
    Library,
    Uploads,
}

impl SearchScope {
    pub const ALL: [Self; 3] = [Self::Catalog, Self::Library, Self::Uploads];

    pub fn label(self) -> &'static str {
        match self {
            Self::Catalog => "Catalog",
            Self::Library => "Library",
            Self::Uploads => "Uploads",
        }
    }

    pub fn requires_account(self) -> bool {
        self != Self::Catalog
    }

    pub fn supported_filters(self) -> &'static [SearchFilter] {
        match self {
            Self::Catalog => &SearchFilter::CATALOG,
            Self::Library => &SearchFilter::ALL,
            Self::Uploads => &[SearchFilter::All],
        }
    }

    pub fn supports(self, filter: SearchFilter) -> bool {
        // The catalog still answers the combined Playlists category.
        self == Self::Catalog || self.supported_filters().contains(&filter)
    }

    fn tab_index(self, filter: SearchFilter) -> usize {
        // Older responses without tab identifiers put filtered results first.
        if filter != SearchFilter::All {
            return 0;
        }
        match self {
            Self::Catalog => 0,
            Self::Library => 1,
            Self::Uploads => 2,
        }
    }

    fn tab_id(self) -> &'static str {
        match self {
            Self::Catalog => "music_search_catalog",
            Self::Library => "music_search_library",
            Self::Uploads => "music_search_upload",
        }
    }
}

/// One search as the app runs it.
#[derive(Clone, Debug, PartialEq)]
pub struct Search {
    pub query: String,
    pub filter: SearchFilter,
    pub scope: SearchScope,
    /// The service's own request params from the chip or spelling link that
    /// led here. They keep its chip order and spelling choice; without them,
    /// the params follow from the filter and scope.
    pub params: Option<String>,
}

impl Search {
    /// Every category of `scope`, as a query typed into the search box.
    pub fn new(query: impl Into<String>, scope: SearchScope) -> Self {
        Self {
            query: query.into(),
            filter: SearchFilter::All,
            scope,
            params: None,
        }
    }

    pub(crate) fn supplies_catalog_chips(&self) -> bool {
        self.scope == SearchScope::Catalog
            && self.filter == SearchFilter::All
            && self.params.is_none()
    }

    pub(crate) fn needs_catalog_chips(&self) -> bool {
        self.scope == SearchScope::Catalog
            && !matches!(self.filter, SearchFilter::All | SearchFilter::Playlists)
            && self.params.is_none()
    }

    fn with_catalog_filter_params(
        &self,
        load_chips: impl FnOnce(&Self) -> Result<Vec<FilterChip>, RejectedSession>,
    ) -> Result<std::borrow::Cow<'_, Self>, RejectedSession> {
        use std::borrow::Cow;
        if !self.needs_catalog_chips() {
            return Ok(Cow::Borrowed(self));
        }
        // A category can be chosen before the query's chips arrive.
        let params = load_chips(&Self::new(&self.query, self.scope))?
            .into_iter()
            .find(|chip| chip.filter == self.filter)
            .and_then(|chip| chip.params);
        Ok(Cow::Owned(Self {
            params,
            ..self.clone()
        }))
    }

    fn read(
        &self,
        chips: Option<&SearchChips>,
        mut fetch: impl FnMut(&Self) -> Result<Page>,
    ) -> Option<Result<Page>> {
        if self.supplies_catalog_chips()
            && let Some(chips) = chips
        {
            let mut page = None;
            chips.get_or_init(|| {
                let result = fetch(self);
                let chips = catalog_chips(&result);
                page = Some(result);
                chips
            });
            // A category job can take over the lookup if it gets here first.
            // In that case this unfiltered job has already been superseded.
            return page;
        }
        let search = self.with_catalog_filter_params(|unfiltered| {
            let mut load = || catalog_chips(&fetch(unfiltered));
            match chips {
                Some(chips) => chips
                    .get_or_init(load)
                    .as_ref()
                    .cloned()
                    .map_err(|_| RejectedSession),
                None => load(),
            }
        });
        Some(
            search
                .map_err(anyhow::Error::from)
                .and_then(|search| fetch(&search)),
        )
    }

    fn request_body(&self, continuation: Option<&str>, params: Option<&str>) -> Result<Value> {
        let mut body = search_request(&self.query, self.filter, self.scope, continuation)?;
        if let Some(params) = params {
            body["params"] = json!(params);
        }
        Ok(body)
    }

    /// This search under a service link that names a query.
    fn follow(&self, endpoint: &Value) -> Option<Self> {
        let endpoint = endpoint.get("searchEndpoint")?;
        let query = endpoint["query"]
            .as_str()
            .filter(|query| !query.trim().is_empty())?;
        Some(Self {
            query: query.to_owned(),
            params: endpoint["params"].as_str().map(str::to_owned),
            ..self.clone()
        })
    }
}

fn catalog_chips(page: &Result<Page>) -> Result<Vec<FilterChip>, RejectedSession> {
    match page {
        Ok(page) => Ok(page.search_filters.clone()),
        Err(error) if session_was_rejected(error) => Err(RejectedSession),
        Err(_) => Ok(Vec::new()),
    }
}

/// A category chip, with the service's params for it when it gave them.
#[derive(Clone, Debug, PartialEq)]
pub struct FilterChip {
    pub filter: SearchFilter,
    pub params: Option<String>,
}

/// The service's spelling note above the results.
#[derive(Clone, Debug, PartialEq)]
pub struct Correction {
    /// The corrected query as shown, with its corrected words in italics.
    pub label: String,
    pub italic: Vec<Range<usize>>,
    pub corrected: Search,
    /// The search as typed, when the results are already for the correction.
    pub original: Option<Search>,
}

/// The link some countries require beside search results, such as "About these results".
#[derive(Clone, Debug, PartialEq)]
pub struct ResultsNotice {
    pub label: String,
    pub url: reqwest::Url,
}

impl Catalog {
    #[cfg(test)]
    pub fn search_filtered(
        &self,
        query: &str,
        filter: SearchFilter,
        scope: SearchScope,
    ) -> Result<Page> {
        self.search(
            &Search {
                filter,
                ..Search::new(query, scope)
            },
            None,
        )
        .context("Search was superseded")?
    }

    pub(crate) fn search(
        &self,
        search: &Search,
        chips: Option<&SearchChips>,
    ) -> Option<Result<Page>> {
        search.read(chips, |search| self.search_results(search, None))
    }

    pub fn search_more(&self, search: &Search, continuation: &Continuation) -> Result<Page> {
        self.search_results(search, Some(continuation))
    }

    fn search_results(&self, search: &Search, continuation: Option<&Continuation>) -> Result<Page> {
        let params = continuation
            .and_then(|cursor| cursor.search_params.clone())
            .or_else(|| search.params.clone().map(std::sync::Arc::new));
        let body = search.request_body(
            continuation.map(Continuation::token),
            params.as_deref().map(String::as_str),
        )?;
        ensure!(
            !search.scope.requires_account() || self.session.is_some(),
            "Connect your Google account to search your library or uploads"
        );
        let response = self.request_with_continuation("search", body, continuation)?;
        let mut page = self.bind_page(
            parse_search_page(&response, search)?,
            &response,
            continuation,
        )?;
        if let Some(cursor) = &mut page.continuation {
            cursor.search_params = params;
        }
        Ok(page)
    }

    pub fn suggestions(&self, query: &str) -> Result<Vec<Suggestion>> {
        let body = json!({"input": query.trim()});
        if self.session.is_some() {
            return parse_suggestions(&self.request(SUGGESTIONS_ENDPOINT, body)?);
        }
        guest_suggestions(&SUGGESTIONS_VISITOR, guest_visitor(), |visitor| {
            self.read(self.visitor_request(SUGGESTIONS_ENDPOINT, body.clone(), visitor)?)
        })
    }
}

/// The first guest visitor YouTube sent suggestions to.
static SUGGESTIONS_VISITOR: OnceLock<HeaderValue> = OnceLock::new();

/// YouTube never sends suggestions to some guest visitors, so an empty reply is asked
/// again as a new one.
fn guest_suggestions(
    suggested: &OnceLock<HeaderValue>,
    guest: Option<&HeaderValue>,
    read: impl Fn(Option<&HeaderValue>) -> Result<Value>,
) -> Result<Vec<Suggestion>> {
    if let Some(visitor) = suggested.get() {
        return parse_suggestions(&read(Some(visitor))?);
    }
    for visitor in [guest, None] {
        let response = read(visitor)?;
        let suggestions = parse_suggestions(&response)?;
        if suggestions.is_empty() {
            continue;
        }
        let visitor = match visitor {
            Some(visitor) => Some(visitor.clone()),
            None => page_visitor(&response, None)?,
        };
        if let Some(visitor) = visitor {
            let _ = suggested.set(visitor);
        }
        return Ok(suggestions);
    }
    Ok(Vec::new())
}

fn search_request(
    query: &str,
    filter: SearchFilter,
    scope: SearchScope,
    continuation: Option<&str>,
) -> Result<Value> {
    let query = query.trim();
    ensure!(
        !query.is_empty(),
        "Enter a song, artist, album, or playlist"
    );
    ensure!(
        scope.supports(filter),
        "Uploads search does not support category filters"
    );
    let params = match (scope, filter.param()) {
        (SearchScope::Catalog, _) if filter == SearchFilter::Playlists => {
            Some("Eg-KAQwIABAAGAAgACgBMABqChAEEAMQCRAFEAo%3D".into())
        }
        (SearchScope::Catalog, _) if filter == SearchFilter::CommunityPlaylists => {
            Some("EgeKAQQoAEABagwQDhAKEAMQBBAJEAU%3D".into())
        }
        (SearchScope::Catalog, _) if filter == SearchFilter::FeaturedPlaylists => {
            Some("EgeKAQQoADgBagwQDhAKEAMQBBAJEAU%3D".into())
        }
        (SearchScope::Catalog, None) => None,
        (SearchScope::Catalog, Some(param)) => Some(format!("EgWKAQ{param}AWoMEA4QChADEAQQCRAF")),
        (SearchScope::Library, None) => Some("agIYBA%3D%3D".into()),
        (SearchScope::Library, Some(param)) => {
            Some(format!("EgWKAQ{param}AWoKEAUQCRADEAoYBA%3D%3D"))
        }
        (SearchScope::Uploads, _) => Some("agIYAw%3D%3D".into()),
    };
    let mut body = json!({"query": query});
    if let Some(params) = params {
        body["params"] = json!(params);
    }
    if let Some(continuation) = continuation {
        body["continuation"] = json!(continuation);
    }
    Ok(body)
}

fn parse_search_page(response: &Value, search: &Search) -> Result<Page> {
    let (query, filter, scope) = (search.query.trim(), search.filter, search.scope);
    ensure!(
        !scope.requires_account()
            || (response["LOGGED_IN"] != false
                && response.pointer("/responseContext/mainAppWebResponseContext/loggedOut")
                    != Some(&json!(true))),
        "YouTube Music did not accept the account session. Connect again."
    );
    let title = format!("Results for \"{query}\"");
    if let Some(contents) = response.get("continuationContents") {
        return parse_page(contents, &title);
    }
    let Some(contents) = response.get("contents") else {
        return parse_page(&json!({"contents": []}), &title);
    };
    let results = if let Some(tabbed) = contents.get("tabbedSearchResultsRenderer") {
        let tabs = tabbed["tabs"]
            .as_array()
            .context("YouTube Music did not return search tabs")?;
        let tab = if tabs
            .iter()
            .any(|tab| tab["tabRenderer"].get("tabIdentifier").is_some())
        {
            tabs.iter()
                .find(|tab| tab["tabRenderer"]["tabIdentifier"] == scope.tab_id())
        } else {
            tabs.get(scope.tab_index(filter))
        };
        tab.and_then(|tab| tab.get("tabRenderer"))
            .filter(|tab| tab["selected"] != false)
            .and_then(|tab| tab.get("content"))
            .context("YouTube Music did not return the requested search scope")?
    } else {
        ensure!(
            !scope.requires_account(),
            "YouTube Music did not return the requested search scope"
        );
        contents
    };
    let mut page = parse_page(results, &title)?;
    // The service orders categories by relevance to each query. Each chip's
    // params repeat that order, so following them keeps every chip in place.
    let list = &results["sectionListRenderer"];
    page.search_filters = entries(&list["header"]["chipCloudRenderer"]["chips"])
        .filter_map(|chip| {
            let chip = &chip["chipCloudChipRenderer"];
            let label = crate::catalog::text(&chip["text"]);
            let &filter = scope
                .supported_filters()
                .iter()
                .find(|filter| filter.label() == label)?;
            Some(FilterChip {
                filter,
                params: chip
                    .pointer("/navigationEndpoint/searchEndpoint/params")
                    .and_then(Value::as_str)
                    .filter(|_| scope == SearchScope::Catalog)
                    .map(str::to_owned),
            })
        })
        .collect();
    page.correction = entries(&list["contents"])
        .filter_map(|section| section.pointer("/itemSectionRenderer/contents")?.as_array())
        .flatten()
        .find_map(|item| parse_correction(item, search));
    let messages = || {
        entries(&list["contents"])
            .filter_map(|section| section.pointer("/itemSectionRenderer/contents")?.as_array())
            .flatten()
            .filter_map(|item| item.get("messageRenderer"))
    };
    page.results_notice = messages().find_map(|message| {
        let button = message.pointer("/button/buttonRenderer")?;
        let label = crate::catalog::text(&button["text"]);
        let url = external_url(button.pointer("/navigationEndpoint/urlEndpoint/url")?)?;
        (!label.is_empty()).then_some(ResultsNotice { label, url })
    });
    page.search_empty = messages()
        .map(|message| {
            (
                crate::catalog::text(&message["text"]),
                crate::catalog::text(&message["subtext"]["messageSubtextRenderer"]["text"]),
            )
        })
        .find(|(title, detail)| !title.is_empty() || !detail.is_empty());
    Ok(page)
}

/// "Showing results for" with a link to the spelling as typed, or "Did you
/// mean" on a search run as typed.
fn parse_correction(item: &Value, search: &Search) -> Option<Correction> {
    let (renderer, original) = match item.get("showingResultsForRenderer") {
        Some(renderer) => (
            renderer,
            Some(search.follow(&renderer["originalQueryEndpoint"])?),
        ),
        None => (item.get("didYouMeanRenderer")?, None),
    };
    let (label, italic) = marked_runs(&renderer["correctedQuery"], "italics");
    Some(Correction {
        label,
        italic,
        corrected: search.follow(&renderer["correctedQueryEndpoint"])?,
        original,
    })
}

/// A text's runs joined, with the byte ranges of the runs that set `mark`.
fn marked_runs(text: &Value, mark: &str) -> (String, Vec<Range<usize>>) {
    let mut label = String::new();
    let mut marked = Vec::new();
    for run in entries(&text["runs"]) {
        let run_text = run["text"].as_str().unwrap_or_default();
        if run[mark] == true {
            marked.push(label.len()..label.len() + run_text.len());
        }
        label.push_str(run_text);
    }
    (label, marked)
}

/// One row of the search box dropdown, in the service's order.
#[derive(Clone, Debug)]
pub enum Suggestion {
    /// A query to search for, shown with the service's bold ranges.
    Query {
        query: String,
        label: String,
        bold: Vec<Range<usize>>,
        history: bool,
        /// The account's token that removes a history row from its search history.
        remove: Option<String>,
    },
    /// An artist, album, song or video to open directly.
    Item(Box<Item>),
}

impl Suggestion {
    pub(crate) fn same_destination(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Query { query: a, .. }, Self::Query { query: b, .. }) => a == b,
            (Self::Item(a), Self::Item(b)) => match (a.as_ref(), b.as_ref()) {
                (Item::Track(a), Item::Track(b)) => a.id == b.id,
                (Item::Collection(a), Item::Collection(b)) => a.id == b.id,
                (Item::Navigation(a), Item::Navigation(b)) => a == b,
                _ => false,
            },
            _ => false,
        }
    }
}

fn parse_suggestions(response: &Value) -> Result<Vec<Suggestion>> {
    let mut suggestions = Vec::new();
    for section in entries(&response["contents"]) {
        for item in entries(&section["searchSuggestionsSectionRenderer"]["contents"]) {
            let (renderer, history) = match item
                .get("historySuggestionRenderer")
                .map(|renderer| (renderer, true))
                .or_else(|| {
                    item.get("searchSuggestionRenderer")
                        .map(|renderer| (renderer, false))
                }) {
                Some(found) => found,
                None => {
                    suggestions
                        .extend(parse_item(item).map(|item| Suggestion::Item(Box::new(item))));
                    continue;
                }
            };
            let query = renderer
                .pointer("/navigationEndpoint/searchEndpoint/query")
                .and_then(Value::as_str)
                .filter(|query| !query.trim().is_empty())
                .context("YouTube Music returned an unreadable search suggestion")?;
            let (mut label, mut bold) = marked_runs(&renderer["suggestion"], "bold");
            if label.trim().is_empty() {
                label = query.to_owned();
                bold.clear();
            }
            let remove = history
                .then(|| renderer.pointer("/serviceEndpoint/feedbackEndpoint/feedbackToken"))
                .flatten()
                .and_then(Value::as_str)
                .map(str::to_owned);
            suggestions.push(Suggestion::Query {
                query: query.to_owned(),
                label,
                bold,
                history,
                remove,
            });
        }
    }
    Ok(suggestions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_search_page(
        response: &Value,
        query: &str,
        filter: SearchFilter,
        scope: SearchScope,
    ) -> Result<Page> {
        super::parse_search_page(
            response,
            &Search {
                filter,
                ..Search::new(query, scope)
            },
        )
    }

    fn tab(name: &str, token: &str, selected: bool) -> Value {
        json!({"tabRenderer":{"selected":selected,"content":{"sectionListRenderer":{"contents":[{
            "musicShelfRenderer":{"title":{"simpleText":name},"contents":[{
                "musicResponsiveListItemRenderer":{
                    "title":{"simpleText":name},
                    "navigationEndpoint":{"browseEndpoint":{"browseId":format!("VL{name}")}}
                }
            }],"continuations":[{"nextContinuationData":{"continuation":token}}]}
        }]}}}})
    }

    #[test]
    fn catalog_filters_use_the_querys_issued_chip_params() -> Result<()> {
        let response = serde_json::from_str(include_str!("fixtures/search/filter-chips.json"))?;
        let search = Search::new("Daft Punk", SearchScope::Catalog);
        for (filter, params) in [
            (
                SearchFilter::Artists,
                "EgWKAQIgAWoSEAUQCRAOEAMQBBAKEBUQEBAR",
            ),
            (SearchFilter::Albums, "EgWKAQIYAWoSEAUQCRAOEAMQBBAKEBUQEBAR"),
            (
                SearchFilter::FeaturedPlaylists,
                "EgeKAQQoADgBahIQBRAJEA4QAxAEEAoQFRAQEBE%3D",
            ),
            (SearchFilter::Songs, "EgWKAQIIAWoSEAUQCRAOEAMQBBAKEBUQEBAR"),
            (SearchFilter::Videos, "EgWKAQIQAWoSEAUQCRAOEAMQBBAKEBUQEBAR"),
            (
                SearchFilter::CommunityPlaylists,
                "EgeKAQQoAEABahIQBRAJEA4QAxAEEAoQFRAQEBE%3D",
            ),
            (
                SearchFilter::Profiles,
                "EgWKAQJYAWoSEAUQCRAOEAMQBBAKEBUQEBAR",
            ),
            (
                SearchFilter::Episodes,
                "EgWKAQJIAWoSEAUQCRAOEAMQBBAKEBUQEBAR",
            ),
            (
                SearchFilter::Podcasts,
                "EgWKAQJQAWoSEAUQCRAOEAMQBBAKEBUQEBAR",
            ),
        ] {
            let filtered = Search {
                filter,
                ..search.clone()
            };
            let resolved = filtered.with_catalog_filter_params(|query| {
                assert_eq!(*query, search);
                Ok(super::parse_search_page(&response, query)
                    .unwrap()
                    .search_filters)
            })?;
            let resolved = resolved.with_catalog_filter_params(|_| {
                panic!("a search with issued params should not reload chips")
            })?;
            assert_eq!(
                resolved.request_body(None, resolved.params.as_deref())?,
                json!({"query":"Daft Punk","params":params}),
            );
            assert_eq!(
                resolved.request_body(Some("search-tail"), resolved.params.as_deref())?,
                json!({"query":"Daft Punk","params":params,"continuation":"search-tail"}),
            );
        }
        let album = Search {
            filter: SearchFilter::Albums,
            ..search
        };
        let missing = album.with_catalog_filter_params(|_| Ok(Vec::new()))?;
        assert_eq!(
            missing.request_body(None, missing.params.as_deref())?,
            json!({"query":"Daft Punk","params":"EgWKAQIYAWoMEA4QChADEAQQCRAF"}),
        );
        Ok(())
    }

    #[test]
    fn catalog_filter_reuses_an_unfiltered_read_already_in_progress() {
        let search = Search::new("Daft Punk", SearchScope::Catalog);
        let albums = Search {
            filter: SearchFilter::Albums,
            ..search.clone()
        };
        let chips = SearchChips::new();
        let (started, ready) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let shared = &chips;
            let request = scope.spawn(move || {
                search
                    .read(Some(shared), |_| {
                        started.send(()).unwrap();
                        blocked.recv().unwrap();
                        Ok(Page {
                            search_filters: vec![FilterChip {
                                filter: SearchFilter::Albums,
                                params: Some("issued-albums-params".into()),
                            }],
                            ..Default::default()
                        })
                    })
                    .unwrap()
                    .unwrap();
            });
            ready.recv().unwrap();
            let filtered = scope.spawn(|| {
                albums
                    .read(Some(&chips), |search| {
                        assert_eq!(
                            search.filter,
                            SearchFilter::Albums,
                            "duplicate unfiltered request"
                        );
                        assert_eq!(search.params.as_deref(), Some("issued-albums-params"));
                        Ok(Page::default())
                    })
                    .unwrap()
                    .unwrap();
            });
            release.send(()).unwrap();
            request.join().unwrap();
            filtered.join().unwrap();
        });
    }

    #[test]
    fn catalog_filter_requests_albums_when_the_chip_lookup_fails() {
        let albums = Search {
            filter: SearchFilter::Albums,
            ..Search::new("Daft Punk", SearchScope::Catalog)
        };
        for transport_failure in [false, true] {
            let mut requests = Vec::new();
            albums
                .read(None, |search| {
                    requests.push(search.request_body(None, search.params.as_deref())?);
                    if search.filter == SearchFilter::All {
                        if transport_failure {
                            anyhow::bail!("Could not reach YouTube Music");
                        }
                        return super::parse_search_page(
                            &json!({"contents": {"tabbedSearchResultsRenderer": {}}}),
                            search,
                        );
                    }
                    Ok(Page::default())
                })
                .unwrap()
                .unwrap();
            assert_eq!(
                requests,
                [
                    json!({"query": "Daft Punk"}),
                    json!({"query": "Daft Punk", "params": "EgWKAQIYAWoMEA4QChADEAQQCRAF"}),
                ]
            );
        }
        let rejected = albums
            .read(None, |search| {
                assert_eq!(search.filter, SearchFilter::All);
                Err(RejectedSession.into())
            })
            .unwrap();
        assert!(rejected.is_err_and(|error| session_was_rejected(&error)));
    }

    #[test]
    fn library_category_and_scope_params_survive_pagination() {
        for (filter, params) in [
            (SearchFilter::All, "agIYBA%3D%3D"),
            (SearchFilter::Songs, "EgWKAQIIAWoKEAUQCRADEAoYBA%3D%3D"),
            (SearchFilter::Videos, "EgWKAQIQAWoKEAUQCRADEAoYBA%3D%3D"),
            (SearchFilter::Albums, "EgWKAQIYAWoKEAUQCRADEAoYBA%3D%3D"),
            (SearchFilter::Artists, "EgWKAQIgAWoKEAUQCRADEAoYBA%3D%3D"),
            (SearchFilter::Playlists, "EgWKAQIoAWoKEAUQCRADEAoYBA%3D%3D"),
            (SearchFilter::Podcasts, "EgWKAQJQAWoKEAUQCRADEAoYBA%3D%3D"),
            (SearchFilter::Episodes, "EgWKAQJIAWoKEAUQCRADEAoYBA%3D%3D"),
        ] {
            let first = search_request(" a song ", filter, SearchScope::Library, None).unwrap();
            assert_eq!(first, json!({"query":"a song","params":params}));
            let more = search_request(
                " a song ",
                filter,
                SearchScope::Library,
                Some("library-token"),
            )
            .unwrap();
            assert_eq!(
                more,
                json!({"query":"a song","params":params,"continuation":"library-token"})
            );
        }
        assert_eq!(
            search_request(
                "a playlist",
                SearchFilter::Playlists,
                SearchScope::Catalog,
                None
            )
            .unwrap()["params"],
            "Eg-KAQwIABAAGAAgACgBMABqChAEEAMQCRAFEAo%3D"
        );
        assert_eq!(
            search_request("an upload", SearchFilter::All, SearchScope::Uploads, None).unwrap()["params"],
            "agIYAw%3D%3D"
        );
    }

    #[test]
    fn search_chips_keep_the_categories_and_order_of_the_selected_scope() {
        use SearchFilter::{CommunityPlaylists, Episodes, Playlists, Profiles, Songs, Videos};
        for (scope, categories) in [
            (
                SearchScope::Catalog,
                [Videos, CommunityPlaylists, Songs, Profiles],
            ),
            (SearchScope::Library, [Songs, Playlists, Videos, Episodes]),
        ] {
            for selected in categories {
                let mut chips =
                    vec![json!({"chipCloudChipRenderer":{"icon":{"iconType":"CLOSE"}}})];
                chips.extend(categories.map(|filter| {
                    json!({"chipCloudChipRenderer":{
                        "text":{"simpleText":filter.label()}, "isSelected":filter == selected,
                        "navigationEndpoint":{"searchEndpoint":{"params":filter.label()}}
                    }})
                }));
                let response = json!({"contents":{"tabbedSearchResultsRenderer":{"tabs":[{"tabRenderer":{
                    "tabIdentifier":scope.tab_id(), "selected":true,
                    "content":{"sectionListRenderer":{"header":{"chipCloudRenderer":{"chips":chips}},"contents":[]}}
                }}]}}});
                let page = parse_search_page(&response, "a song", selected, scope).unwrap();
                let actual: Vec<_> = page
                    .search_filters
                    .iter()
                    .map(|chip| (chip.filter, chip.params.as_deref()))
                    .collect();
                assert_eq!(
                    actual,
                    categories.map(|filter| (
                        filter,
                        (scope == SearchScope::Catalog).then(|| filter.label())
                    ))
                );
            }
        }
        assert_eq!(
            search_request("a song", SearchFilter::Profiles, SearchScope::Catalog, None).unwrap()["params"],
            "EgWKAQJYAWoMEA4QChADEAQQCRAF"
        );
    }

    #[test]
    fn spelling_corrections_link_to_the_corrected_and_typed_searches() {
        // Captured from signed-out searches for "taylor swfit love story" and
        // for "radiohed" through its "Search instead for" link.
        let typed = Search::new("taylor swfit love story", SearchScope::Catalog);
        let page = super::parse_search_page(
            &serde_json::from_str(include_str!("fixtures/search/showing_results_for.json"))
                .unwrap(),
            &typed,
        )
        .unwrap();
        let correction = page.correction.unwrap();
        assert_eq!(correction.label, "taylor swift love story");
        assert_eq!(
            correction
                .italic
                .iter()
                .map(|range| correction.label.get(range.clone()))
                .collect::<Vec<_>>(),
            [Some("swift")]
        );
        assert_eq!(
            correction.corrected,
            Search::new("taylor swift love story", SearchScope::Catalog)
        );
        // "Search instead for" runs the query exactly as typed.
        assert_eq!(
            correction.original,
            Some(Search {
                params: Some("QgIIAQ%3D%3D".into()),
                ..typed
            })
        );
        // Each chip carries the params that keep all nine chips on its page.
        assert_eq!(page.search_filters.len(), 9);
        let profiles = page
            .search_filters
            .iter()
            .find(|chip| chip.filter == SearchFilter::Profiles)
            .unwrap();
        assert_eq!(
            profiles.params.as_deref(),
            Some("EgWKAQJYAWoSEAQQAxAFEAkQChAQEBUQDhAR")
        );

        let exact = Search {
            params: Some("QgIIAQ%3D%3D".into()),
            ..Search::new("radiohed", SearchScope::Catalog)
        };
        let correction = super::parse_search_page(
            &serde_json::from_str(include_str!("fixtures/search/did_you_mean.json")).unwrap(),
            &exact,
        )
        .unwrap()
        .correction
        .unwrap();
        assert_eq!(correction.label, "radiohead");
        assert_eq!(
            correction.corrected,
            Search::new("radiohead", SearchScope::Catalog)
        );
        assert_eq!(correction.original, None);
    }

    #[test]
    fn account_tabs_never_fall_back_to_public_or_stale_scope_contents() {
        let mut response = json!({"contents":{"tabbedSearchResultsRenderer":{"tabs":[
            tab("Public", "public-token", false),
            tab("Library", "library-token", true),
            tab("Uploads", "uploads-token", false)
        ]}}});
        let library =
            parse_search_page(&response, "test", SearchFilter::All, SearchScope::Library).unwrap();
        assert_eq!(library.shelves.len(), 1);
        assert_eq!(library.shelves[0].items[0].title(), "Library");
        assert_eq!(
            library.continuation.as_ref().map(Continuation::token),
            Some("library-token")
        );
        assert!(
            parse_search_page(&response, "test", SearchFilter::All, SearchScope::Catalog).is_err()
        );
        assert!(
            parse_search_page(&response, "test", SearchFilter::Songs, SearchScope::Library)
                .is_err()
        );

        let tabs = &mut response["contents"]["tabbedSearchResultsRenderer"]["tabs"];
        tabs[1]["tabRenderer"]["selected"] = json!(false);
        tabs[2]["tabRenderer"]["selected"] = json!(true);
        let uploads =
            parse_search_page(&response, "test", SearchFilter::All, SearchScope::Uploads).unwrap();
        assert_eq!(uploads.shelves[0].items[0].title(), "Uploads");
        assert_eq!(
            uploads.continuation.as_ref().map(Continuation::token),
            Some("uploads-token")
        );

        let filtered = json!({"contents":{"tabbedSearchResultsRenderer":{"tabs":[
            tab("Library songs", "library-songs-token", true),
            tab("Stale library", "stale-library-token", false)
        ]}}});
        let songs = parse_search_page(&filtered, "test", SearchFilter::Songs, SearchScope::Library)
            .unwrap();
        assert_eq!(songs.shelves[0].items[0].title(), "Library songs");
        assert_eq!(
            songs.continuation.as_ref().map(Continuation::token),
            Some("library-songs-token")
        );

        let missing = json!({"contents":{"tabbedSearchResultsRenderer":{"tabs":[
            tab("Public", "public-token", true)
        ]}}});
        assert!(
            parse_search_page(&missing, "test", SearchFilter::All, SearchScope::Library).is_err()
        );
        for scope in [SearchScope::Library, SearchScope::Uploads] {
            assert!(
                parse_search_page(
                    &json!({"contents":{"musicShelfRenderer":{}}}),
                    "test",
                    SearchFilter::All,
                    scope
                )
                .is_err()
            );
        }

        let continuation = json!({"continuationContents":{"musicShelfContinuation":{
            "contents":[{"musicResponsiveListItemRenderer":{
                "title":{"simpleText":"More library results"},
                "navigationEndpoint":{"browseEndpoint":{"browseId":"VLmore"}}
            }}],
            "continuations":[{"nextContinuationData":{"continuation":"next-library-token"}}]
        }}});
        let more = parse_search_page(
            &continuation,
            "test",
            SearchFilter::Songs,
            SearchScope::Library,
        )
        .unwrap();
        assert_eq!(more.shelves[0].items[0].title(), "More library results");
        assert_eq!(
            more.continuation.as_ref().map(Continuation::token),
            Some("next-library-token")
        );
        let mut logged_out = continuation.clone();
        logged_out["responseContext"] = json!({"mainAppWebResponseContext":{"loggedOut":true}});
        let mut not_logged_in = continuation;
        not_logged_in["LOGGED_IN"] = json!(false);
        for rejected in [logged_out, not_logged_in] {
            assert!(
                parse_search_page(&rejected, "test", SearchFilter::Songs, SearchScope::Library)
                    .is_err()
            );
        }
    }

    #[test]
    fn identified_search_tabs_select_scope_independently_of_category_and_position() {
        let mut public = tab("Catalog", "public-token", false);
        public["tabRenderer"]["tabIdentifier"] = json!("music_search_catalog");
        let mut library = tab("Library songs", "library-token", true);
        library["tabRenderer"]["tabIdentifier"] = json!("music_search_library");
        for tabs in [vec![public.clone(), library.clone()], vec![library, public]] {
            let mut response = json!({"contents":{"tabbedSearchResultsRenderer":{"tabs":tabs}}});
            let songs =
                parse_search_page(&response, "test", SearchFilter::Songs, SearchScope::Library)
                    .unwrap();
            assert_eq!(songs.shelves[0].items[0].title(), "Library songs");
            assert_eq!(
                songs.continuation.as_ref().map(Continuation::token),
                Some("library-token")
            );
            for scope in [SearchScope::Catalog, SearchScope::Uploads] {
                assert!(parse_search_page(&response, "test", SearchFilter::All, scope).is_err());
            }
            for tab in response["contents"]["tabbedSearchResultsRenderer"]["tabs"]
                .as_array_mut()
                .unwrap()
            {
                tab["tabRenderer"]["tabIdentifier"] = json!("unknown_scope");
            }
            assert!(
                parse_search_page(&response, "test", SearchFilter::Songs, SearchScope::Library)
                    .is_err()
            );
        }
    }

    #[test]
    fn a_guest_youtube_sends_no_suggestions_asks_as_a_new_visitor_and_stays_one() {
        let reply = |visitor: Option<&HeaderValue>| {
            Ok(match visitor.map(|visitor| visitor.to_str().unwrap()) {
                Some("unlucky") => json!({"contents":[{"searchSuggestionsSectionRenderer":{}}]}),
                visitor => json!({
                    "responseContext":{"visitorData":"lucky"},
                    "contents":[{"searchSuggestionsSectionRenderer":{"contents":[{
                        "searchSuggestionRenderer":{"navigationEndpoint":{"searchEndpoint":{
                            "query":visitor.unwrap_or("new visitor")
                        }}}
                    }]}}]
                }),
            })
        };
        let query = |suggestions: Vec<Suggestion>| match suggestions.as_slice() {
            [Suggestion::Query { query, .. }] => query.clone(),
            other => panic!("Expected one query, got {} rows", other.len()),
        };
        let unlucky = HeaderValue::from_static("unlucky");
        let suggested = OnceLock::new();
        let first = guest_suggestions(&suggested, Some(&unlucky), reply).unwrap();
        assert_eq!(query(first), "new visitor");
        let next = guest_suggestions(&suggested, Some(&unlucky), reply).unwrap();
        assert_eq!(query(next), "lucky");
    }

    #[test]
    fn suggestions_use_canonical_queries_and_keep_server_order() {
        let response = json!({"contents":[
            {"searchSuggestionsSectionRenderer":{"contents":[
                {"historySuggestionRenderer":{
                    "navigationEndpoint":{"searchEndpoint":{"query":"a previous search"}},
                    "suggestion":{"runs":[{"text":"a ","bold":true},{"text":"previous search"}]},
                    "serviceEndpoint":{"feedbackEndpoint":{"feedbackToken":"remove-previous"}}
                }},
                {"searchSuggestionRenderer":{"navigationEndpoint":{"searchEndpoint":{"query":"A suggested search"}}}}
            ]}},
            {"searchSuggestionsSectionRenderer":{"contents":[
                {"musicResponsiveListItemRenderer":{
                    "flexColumns":[
                        {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"An artist"}]}}},
                        {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"1M monthly audience"}]}}}
                    ],
                    "navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}
                }},
                {"musicResponsiveListItemRenderer":{
                    "flexColumns":[
                        {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"A song"}]}}},
                        {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[
                            {"text":"Song"},{"text":" • "},
                            {"text":"An artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}
                        ]}}}
                    ],
                    "playlistItemData":{"videoId":"abcdefghijk"}
                }}
            ]}}
        ]});
        let suggestions = parse_suggestions(&response).unwrap();
        let Suggestion::Query {
            query,
            label,
            bold,
            history: true,
            remove,
        } = &suggestions[0]
        else {
            panic!("expected a history query first");
        };
        assert_eq!(query, "a previous search");
        assert_eq!(remove.as_deref(), Some("remove-previous"));
        assert_eq!(label.get(bold[0].clone()), Some("a "));
        assert!(matches!(
            &suggestions[1],
            Suggestion::Query { query, label, history: false, remove: None, .. }
                if query == "A suggested search" && label == query
        ));
        assert!(matches!(
            &suggestions[2],
            Suggestion::Item(item) if matches!(item.as_ref(), Item::Collection(artist) if artist.id == "UCartist")
        ));
        assert!(matches!(
            &suggestions[3],
            Suggestion::Item(item) if matches!(item.as_ref(), Item::Track(song) if song.id == "abcdefghijk" && song.artist == "An artist")
        ));
        assert!(
            parse_suggestions(&json!({"contents":[]}))
                .unwrap()
                .is_empty()
        );
        assert!(parse_suggestions(&json!({"contents":[{"searchSuggestionsSectionRenderer":{"contents":[
            {"searchSuggestionRenderer":{"suggestion":{"simpleText":"Missing canonical query"}}}
        ]}}]})).is_err());
    }

    #[test]
    fn invalid_combinations_and_guest_account_scopes_fail_before_http() {
        let catalog = Catalog::new().unwrap();
        for scope in [SearchScope::Library, SearchScope::Uploads] {
            assert!(
                catalog
                    .search_filtered("a song", SearchFilter::All, scope)
                    .unwrap_err()
                    .to_string()
                    .contains("Connect your Google account")
            );
        }
        let continuation = parse_page(
            &json!({"contents":[],"nextContinuationData":{"continuation":"token"}}),
            "Search",
        )
        .unwrap()
        .continuation
        .unwrap();
        for filter in SearchFilter::ALL
            .into_iter()
            .filter(|filter| *filter != SearchFilter::All)
        {
            assert!(!SearchScope::Uploads.supports(filter));
            assert!(
                catalog
                    .search_filtered("a song", filter, SearchScope::Uploads)
                    .unwrap_err()
                    .to_string()
                    .contains("does not support category filters")
            );
            assert!(
                catalog
                    .search_more(
                        &Search {
                            filter,
                            ..Search::new("a song", SearchScope::Uploads)
                        },
                        &continuation
                    )
                    .is_err()
            );
        }
        assert!(
            catalog
                .search_filtered("  ", SearchFilter::All, SearchScope::Catalog)
                .is_err()
        );
        let empty = parse_search_page(
            &json!({}),
            "no results",
            SearchFilter::All,
            SearchScope::Catalog,
        )
        .unwrap();
        assert!(empty.shelves.is_empty());
    }

    #[test]
    fn empty_search_keeps_the_service_message_and_no_chips() {
        let response = json!({"contents":{"tabbedSearchResultsRenderer":{"tabs":[{"tabRenderer":{
            "tabIdentifier":"music_search_catalog",
            "selected":true,
            "content":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[
                {"didYouMeanRenderer":{
                    "correctedQuery":{"runs":[{"text":"zxcvbnm","italics":true}]},
                    "correctedQueryEndpoint":{"searchEndpoint":{"query":"zxcvbnm"}}
                }},
                {"messageRenderer":{
                    "text":{"runs":[{"text":"No results for \"zqxjkvbnm\"."}]},
                    "subtext":{"messageSubtextRenderer":{"text":{"runs":[{"text":"Try different keywords"}]}}}
                }}
            ]}}]}}
        }}]}}});
        let page = parse_search_page(
            &response,
            "\"zqxjkvbnm\"",
            SearchFilter::All,
            SearchScope::Catalog,
        )
        .unwrap();
        assert!(page.shelves.is_empty());
        assert!(page.search_filters.is_empty());
        assert_eq!(
            page.search_empty,
            Some((
                "No results for \"zqxjkvbnm\".".into(),
                "Try different keywords".into()
            ))
        );
        assert_eq!(page.correction.unwrap().label, "zxcvbnm");
    }

    #[test]
    fn a_results_notice_does_not_hide_the_empty_message() {
        let search = |url: &str| {
            let response = serde_json::json!({"contents":{"tabbedSearchResultsRenderer":{"tabs":[{"tabRenderer":{
                "tabIdentifier":"music_search_catalog",
                "selected":true,
                "content":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[
                    {"messageRenderer":{"button":{"buttonRenderer":{
                        "text":{"simpleText":"About these results"},
                        "navigationEndpoint":{"urlEndpoint":{"url":url}}
                    }}}},
                    {"messageRenderer":{"text":{"runs":[{"text":"No results"}]}}}
                ]}}]}}
            }}]}}});
            parse_search_page(&response, "zqxjk", SearchFilter::All, SearchScope::Catalog).unwrap()
        };
        let page = search("https://www.youtube.com/howyoutubeworks/product-features/search/");
        let notice = page.results_notice.unwrap();
        assert_eq!(notice.label, "About these results");
        assert_eq!(
            notice.url.as_str(),
            "https://www.youtube.com/howyoutubeworks/product-features/search/"
        );
        assert_eq!(
            page.search_empty,
            Some(("No results".into(), String::new()))
        );
        assert_eq!(search("file:///etc/passwd").results_notice, None);
    }

    #[test]
    #[ignore = "uses the public YouTube Music search and suggestions endpoints"]
    fn live_public_search_and_suggestions() {
        let catalog = Catalog::new().unwrap();
        for (filter, query) in [
            (SearchFilter::All, "Khruangbin"),
            (SearchFilter::Songs, "Khruangbin"),
            (SearchFilter::Videos, "Khruangbin"),
            (SearchFilter::Albums, "Khruangbin"),
            (SearchFilter::Artists, "Khruangbin"),
            (SearchFilter::Playlists, "Khruangbin"),
            (SearchFilter::Podcasts, "science"),
            (SearchFilter::Episodes, "science"),
        ] {
            let page = catalog
                .search_filtered(query, filter, SearchScope::Catalog)
                .unwrap();
            assert!(
                !page.shelves.is_empty(),
                "{} returned no results",
                filter.label()
            );
            if filter == SearchFilter::Songs {
                let continuation = page
                    .continuation
                    .as_ref()
                    .expect("song search should paginate");
                let more = catalog
                    .search_more(
                        &Search {
                            filter,
                            ..Search::new(query, SearchScope::Catalog)
                        },
                        continuation,
                    )
                    .unwrap();
                assert!(!more.tracks().is_empty());
            }
        }
        assert!(!catalog.suggestions("Khru").unwrap().is_empty());
    }
}
