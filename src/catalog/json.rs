use serde_json::Value;
use std::collections::HashMap;

pub(super) const SECONDARY_SECTIONS: &str =
    "/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer";

/// Missing or malformed optional lists have no entries.
pub(crate) fn entries(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// A name or label. Like the web page, it shows several spaces in a row as one.
pub fn text(value: &Value) -> String {
    single_spaced(&preformatted_text(value))
}

pub(super) fn single_spaced(text: &str) -> String {
    let mut spaced = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch != ' ' || !spaced.ends_with(' ') {
            spaced.push(ch);
        }
    }
    spaced
}

/// Text whose spacing the web keeps, such as a description or lyrics.
pub(crate) fn preformatted_text(value: &Value) -> String {
    if let Some(s) = value["simpleText"].as_str() {
        return s.to_owned();
    }
    entries(&value["runs"])
        .filter_map(|r| r["text"].as_str())
        .collect()
}

/// The first value under `key`, depth first, where a key an object holds wins over a
/// deeper one.
pub fn find<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let [found] = find_each(value, [key]);
    found
}

/// `find` for several keys in one walk, each result the one `find` gives for its key.
/// Most of a response's landmarks are absent, and each separate miss walks all of it.
pub(super) fn find_each<'a, const N: usize>(
    value: &'a Value,
    keys: [&str; N],
) -> [Option<&'a Value>; N] {
    fn walk<'a, const N: usize>(
        value: &'a Value,
        keys: &[&str; N],
        found: &mut [Option<&'a Value>; N],
        missing: &mut usize,
    ) {
        match value {
            Value::Object(map) => {
                // Objects hold few keys, so comparing them beats hashing each wanted key.
                for (name, hit) in map {
                    if let Some(slot) = keys
                        .iter()
                        .position(|key| key == name)
                        .and_then(|index| found.get_mut(index))
                        && slot.is_none()
                    {
                        *slot = Some(hit);
                        *missing -= 1;
                    }
                }
                for child in map.values() {
                    if *missing == 0 {
                        return;
                    }
                    walk(child, keys, found, missing);
                }
            }
            Value::Array(items) => {
                for child in items {
                    if *missing == 0 {
                        return;
                    }
                    walk(child, keys, found, missing);
                }
            }
            _ => {}
        }
    }
    let mut found = [None; N];
    let mut missing = N;
    walk(value, &keys, &mut found, &mut missing);
    found
}

pub(crate) fn thumbnail(value: &Value) -> Option<String> {
    listed_thumbnail(find(value, "thumbnails")?)
}

/// The listed picture closest to a card's size. Podcast covers come in fixed sizes whose URLs
/// can't be derived from each other, so those carry the largest one for [`larger_cover`].
pub(super) fn listed_thumbnail(thumbnails: &Value) -> Option<String> {
    let width = |thumbnail: &&Value| thumbnail["width"].as_u64().unwrap_or(0);
    let secure = |thumbnail: &&Value| {
        thumbnail["url"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://"))
    };
    let listed = entries(thumbnails)
        .filter(secure)
        .min_by_key(|thumbnail| width(thumbnail).abs_diff(360))?;
    let largest = entries(thumbnails).filter(secure).max_by_key(width)?;
    let url = listed["url"].as_str()?;
    let fixed = ["pl_c", "podcasts_artwork"]
        .iter()
        .any(|kind| url.starts_with(&format!("https://i.ytimg.com/{kind}/")));
    Some(if fixed && width(&largest) > width(&listed) {
        format!("{url}#{}", largest["url"].as_str()?)
    } else {
        url.to_owned()
    })
}

/// A cover's URL and, if [`listed_thumbnail`] found one, that of a larger copy.
pub(crate) fn larger_cover(url: &str) -> (&str, Option<&str>) {
    match url.split_once('#') {
        Some((listed, larger)) => (listed, Some(larger)),
        None => (url, None),
    }
}

pub(crate) fn duration(s: &str) -> Option<u64> {
    let parts: Vec<_> = s.trim().split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let mut seconds = 0_u64;
    for (i, part) in parts.iter().enumerate() {
        let n = part.parse::<u64>().ok()?;
        if i > 0 && n >= 60 {
            return None;
        }
        seconds = seconds.checked_mul(60)?.checked_add(n)?;
    }
    Some(seconds)
}

pub(crate) fn valid_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

pub(crate) fn valid_service_params(params: &str) -> bool {
    if params.len() > 8192 {
        return false;
    }
    let mut bytes = params.bytes();
    while let Some(byte) = bytes.next() {
        let valid = if byte == b'%' {
            bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit())
                && bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit())
        } else {
            byte.is_ascii_alphanumeric() || b"_-+=/.~".contains(&byte)
        };
        if !valid {
            return false;
        }
    }
    true
}

pub(super) fn valid_browse_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

pub(super) fn valid_artist_id(id: &str) -> bool {
    id.starts_with("UC") && id.len() > 2 && valid_browse_id(id)
}

pub(super) fn run_browse_id(run: &Value) -> Option<&str> {
    run.pointer("/navigationEndpoint/browseEndpoint/browseId")?
        .as_str()
}

pub(super) fn valid_show_id(id: &str) -> bool {
    id.starts_with("MPSP") && id.len() > 4 && valid_browse_id(id)
}

pub(super) fn description_links(
    description: &Value,
) -> Vec<(std::ops::Range<usize>, reqwest::Url)> {
    if description["simpleText"].is_string() {
        return Vec::new();
    }
    let mut offset = 0;
    entries(&description["runs"])
        .filter_map(|run| {
            let text = run["text"].as_str()?;
            let start = offset;
            offset += text.len();
            let url = external_url(run.pointer("/navigationEndpoint/urlEndpoint/url")?)?;
            (!text.is_empty()).then_some((start..offset, url))
        })
        .collect()
}

/// A web link from YouTube's text that is safe to hand to the browser.
pub(crate) fn external_url(url: &Value) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(url.as_str()?).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

pub(super) fn command_entities(update: &Value) -> HashMap<&str, &Value> {
    entries(&update["entityBatchUpdate"]["mutations"])
        .filter_map(|mutation| {
            Some((
                mutation["entityKey"].as_str()?,
                mutation.pointer("/payload/commandEntity/command")?,
            ))
        })
        .collect()
}

pub(super) fn secondary_sections(data: &Value) -> Option<&Value> {
    data.pointer(SECONDARY_SECTIONS)
        .or_else(|| data.pointer("/continuationContents/sectionListContinuation"))
}
