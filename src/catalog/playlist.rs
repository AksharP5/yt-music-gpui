use super::{
    items::{parse_item, parse_shelves},
    json::{command_entities, entries, find},
    types::{
        Continuation, Item, Page, PlaylistSuggestion, PlaylistSuggestions, PlaylistTarget,
        SortChoice,
    },
};
use anyhow::{Result, bail};
use serde_json::Value;
use std::collections::HashSet;

pub(super) fn parse_playlist_suggestions(
    response: &Value,
    playlist_id: &str,
    previous: &Continuation,
) -> Result<PlaylistSuggestions> {
    let payload = &response["continuationContents"];
    let (shelf, related) = if let Some(sections) = payload
        .pointer("/sectionListContinuation/contents")
        .and_then(Value::as_array)
    {
        let mut related = Vec::new();
        for section in sections {
            if section.get("musicCarouselShelfRenderer").is_some() {
                parse_shelves(section, &mut related);
            }
        }
        let shelf = sections
            .iter()
            .find_map(|section| section.get("musicShelfRenderer"))
            .unwrap_or(&Value::Null);
        (shelf, Some(related))
    } else if let Some(shelf) = payload
        .get("musicShelfContinuation")
        .filter(|shelf| shelf.is_object())
    {
        (shelf, None)
    } else {
        bail!("YouTube Music returned an unrecognized playlist Suggestions response");
    };
    let playlist_id = playlist_id.strip_prefix("VL").unwrap_or(playlist_id);
    let tracks = entries(&shelf["contents"])
        .filter_map(|entry| {
            let row = entry.get("musicResponsiveListItemRenderer")?;
            let Item::Track(track) = parse_item(entry)? else {
                return None;
            };
            let addable = suggestion_addable(row, playlist_id, &track.id);
            Some(PlaylistSuggestion {
                track: std::sync::Arc::unwrap_or_clone(track),
                addable,
            })
        })
        .collect();
    let reload = entries(&shelf["continuations"]).find_map(|entry| {
        let token = entry
            .pointer("/reloadContinuationData/continuation")?
            .as_str()?;
        Continuation::from_page(token, response, previous.session.clone(), Some(previous)).ok()
    });
    Ok(PlaylistSuggestions {
        tracks,
        reload,
        related,
        auto_reload_when_empty: shelf["autoReloadWhenEmpty"].as_bool().unwrap_or(false),
    })
}

fn suggestion_addable(row: &Value, playlist_id: &str, video_id: &str) -> bool {
    let Some(endpoint) = row.pointer(
        "/fixedColumns/1/musicResponsiveListItemFixedColumnRenderer/button/buttonRenderer/command/playlistEditEndpoint",
    ) else {
        return false;
    };
    let Some(target) = endpoint["playlistId"].as_str() else {
        return false;
    };
    let Some([action]) = endpoint["actions"].as_array().map(Vec::as_slice) else {
        return false;
    };
    !playlist_id.is_empty()
        && target.strip_prefix("VL").unwrap_or(target) == playlist_id
        && action["action"] == "ACTION_ADD_VIDEO"
        && action["addedVideoId"] == video_id
}

pub(super) fn playlist_header_playback(
    data: &Value,
    header: &Value,
) -> Option<(bool, PlaylistTarget, PlaylistTarget)> {
    let buttons = &header["buttons"];
    let play_key = find(buttons, "musicPlayButtonRenderer")?["onTapCommandEntityKey"].as_str()?;
    let toggle = entries(buttons)
        .filter_map(|button| button.get("toggleButtonRenderer"))
        .find(|button| {
            button
                .pointer("/defaultIcon/iconType")
                .and_then(Value::as_str)
                == Some("MUSIC_SHUFFLE")
        })?;
    let shuffled = toggle["isToggled"].as_bool()?;
    let change = &toggle[if shuffled {
        "toggledServiceEndpoint"
    } else {
        "defaultServiceEndpoint"
    }];
    let toggle_key =
        entries(&change["commandExecutorCommand"]["commands"]).find_map(|command| {
            command
                .pointer("/executeEntityCommand/commandEntityKey")?
                .as_str()
        })?;
    let commands = command_entities(&data["frameworkUpdates"]);
    let normal = PlaylistTarget::from_navigation(commands.get(play_key)?)?;
    let mutations = command_entities(commands.get(toggle_key)?.get("entityUpdateCommand")?);
    let alternate = PlaylistTarget::from_navigation(mutations.get(play_key)?)?;
    if normal.playlist_id().is_none() || normal.playlist_id() != alternate.playlist_id() {
        return None;
    }
    Some(if shuffled {
        (shuffled, alternate, normal)
    } else {
        (shuffled, normal, alternate)
    })
}

/// A playlist's Sort options. Each one names a command entity sent alongside
/// the page, and that entity holds the continuation that reloads the songs.
pub(super) fn playlist_sort(data: &Value, playlist_shelf: Option<&Value>) -> Vec<SortChoice> {
    let Some(menu) = playlist_shelf
        .and_then(|shelf| shelf.pointer("/header/musicSideAlignedItemRenderer/startItems"))
        .and_then(|items| find(items, "sortFilterSubMenuRenderer"))
    else {
        return Vec::new();
    };
    let commands = command_entities(&data["frameworkUpdates"]);
    entries(&menu["subMenuItems"])
        .filter_map(|item| {
            let label = item["title"].as_str()?.trim();
            let endpoint = &item["navigationEndpoint"];
            let command = endpoint
                .pointer("/executeEntityCommand/commandEntityKey")
                .and_then(Value::as_str)
                .and_then(|key| commands.get(key).copied())
                .unwrap_or(endpoint);
            let token = command
                .pointer("/browseSectionListReloadEndpoint/continuation/reloadContinuationData/continuation")?
                .as_str()
                .filter(|token| !token.is_empty())?;
            (!label.is_empty()).then(|| SortChoice {
                label: label.to_owned(),
                selected: item["selected"].as_bool().unwrap_or(false),
                reload: Some(Continuation::new(token)),
            })
        })
        .collect()
}

pub(crate) fn playlist_metadata_visible(
    page: &Page,
    additions: &[String],
    removals: &[String],
) -> bool {
    playlist_occurrences_visible(
        page,
        if page.continuation.is_some() {
            &[]
        } else {
            additions
        },
        removals,
    )
}

fn playlist_occurrences(page: &Page) -> impl Iterator<Item = &str> {
    page.shelves
        .iter()
        .flat_map(|shelf| &shelf.items)
        .filter_map(|item| match item {
            Item::Track(track) => track.details.set_video_id.as_deref(),
            _ => None,
        })
}

pub(crate) fn playlist_occurrences_visible(
    page: &Page,
    additions: &[String],
    removals: &[String],
) -> bool {
    let occurrences: HashSet<_> = playlist_occurrences(page).collect();
    !removals
        .iter()
        .any(|removed| occurrences.contains(removed.as_str()))
        && additions
            .iter()
            .all(|added| occurrences.contains(added.as_str()))
}

/// Compare retained row order. A matching short prefix cannot verify the loaded order.
pub(crate) fn playlist_order_visible(page: &Page, order: &Page) -> Option<bool> {
    let expected: Vec<_> = playlist_occurrences(order).collect();
    let known: HashSet<_> = expected.iter().copied().collect();
    let mut matched = 0;
    for id in playlist_occurrences(page).filter(|id| known.contains(id)) {
        if expected.get(matched) != Some(&id) {
            return Some(false);
        }
        matched += 1;
    }
    (matched != 0 && matched == expected.len()).then_some(true)
}
