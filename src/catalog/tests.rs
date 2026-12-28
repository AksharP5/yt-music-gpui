use super::*;
use crate::auth::Session;
use anyhow::Result;
use serde_json::{Value, json};
use std::sync::Arc;

mod browse;
mod client;
mod home;
mod items;
mod live;
mod playlist;
mod podcast;

pub(super) fn responsive_song(video_id: &str, title: &str) -> Value {
    json!({"musicResponsiveListItemRenderer":{
        "playlistItemData":{"videoId":video_id},
        "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{
            "text":{"runs":[{"text":title,"navigationEndpoint":{"watchEndpoint":{"videoId":video_id}}}]}
        }}]
    }})
}

pub(super) fn playlist_page(occurrences: &[&str], partial: bool) -> Page {
    let video_id = "abcdefghijk";
    let mut rows: Vec<_> = occurrences
        .iter()
        .map(|occurrence| {
            let mut row = responsive_song(video_id, "Repeated song");
            row["musicResponsiveListItemRenderer"]["menu"] = json!({"menuRenderer":{"items":[{
                "menuServiceItemRenderer":{"serviceEndpoint":{"playlistEditEndpoint":{
                    "playlistId":"PLsynthetic","actions":[{
                        "action":"ACTION_REMOVE_VIDEO","removedVideoId":video_id,"setVideoId":occurrence
                    }]
                }}}
            }]}});
            row
        })
        .collect();
    if partial {
        rows.push(json!({"continuationItemRenderer":{
            "continuationEndpoint":{"continuationCommand":{"token":"tail"}}
        }}));
    }
    parse_page(
        &json!({"contents":{"twoColumnBrowseResultsRenderer":{
            "secondaryContents":{"sectionListRenderer":{"contents":[
                {"musicPlaylistShelfRenderer":{"playlistId":"PLsynthetic","contents":rows}}
            ]}}
        }}}),
        "Playlist",
    )
    .unwrap()
}

pub(crate) fn episode_row() -> Value {
    episode("abcdefghijk", "An episode")
}

pub(crate) fn episode(id: &str, title: &str) -> Value {
    json!({"musicMultiRowListItemRenderer":{
        "title":{"runs":[{"text":title,"navigationEndpoint":{
            "browseEndpoint":{"browseId":format!("MPED{id}")}
        }}]},
        "onTap":{"watchEndpoint":{
            "videoId":id,"params":"issued-params%3D",
            "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":PODCAST_EPISODE}}
        }},
        "subtitle":{"runs":[{"text":"42K views"},{"text":" • "},{"text":"2d ago"}]},
        "description":{"runs":[{"text":"Episode summary"}]},
        "playbackProgress":{"musicPlaybackProgressRenderer":{
            "durationText":{"runs":[{"text":" • "},{"text":"2 hr 32 min"}]},
            "playbackProgressPercentage":37,
            "videoPlaybackPositionFeedbackToken":"synthetic-progress-secret"
        }}
    }})
}

pub(super) fn episode_response() -> Value {
    json!({"contents":{"twoColumnBrowseResultsRenderer":{
        "tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[{
            "musicResponsiveHeaderRenderer":{
                "title":{"runs":[{"text":"An episode"}]},
                "straplineTextOne":{"runs":[{"text":"The show","navigationEndpoint":{
                    "browseEndpoint":{"browseId":"MPSPPLshow"}
                }}]},
                "subtitle":{"runs":[{"text":"42K views • 2d ago"}]},
                "progress":{"musicPlaybackProgressRenderer":{
                    "durationText":{"runs":[{"text":" • "},{"text":"2 hr 32 min"}]},
                    "playbackProgressPercentage":37
                }},
                "buttons":[{"musicPlayButtonRenderer":{"playNavigationEndpoint":{
                    "watchEndpoint":{
                        "videoId":"abcdefghijk","params":"issued-params%3D",
                        "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":PODCAST_EPISODE}}
                    }
                }}}]
            }
        }]}}}}],
        "secondaryContents":{"sectionListRenderer":{"contents":[{
            "musicDescriptionShelfRenderer":{"description":{"runs":[
                {"text":"The full episode description.\n"},
                {"text":"04:05","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk","startTimeSeconds":245}}},
                {"text":" First topic"}
            ]}}
        }]}}
    }},"frameworkUpdates":{"musicDescriptionShelfRenderer":{"description":{"runs":[
        {"text":"00:00","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}}},
        {"text":" Unrelated description"}
    ]}}}})
}

pub(super) fn chapter_link(label: &str, start: Option<Value>, video_id: &str) -> Value {
    let mut endpoint = json!({"videoId":video_id});
    if let Some(start) = start {
        endpoint["startTimeSeconds"] = start;
    }
    json!({"text":label,"navigationEndpoint":{"watchEndpoint":endpoint}})
}

#[track_caller]
pub(super) fn bind_first_page(catalog: &Catalog, response: &Value, title: &str) -> Result<Page> {
    catalog.bind_page(parse_page(response, title).unwrap(), response, None)
}

pub(super) fn synthetic_session(authuser: &str, data_sync_id: &str) -> Arc<Session> {
    let data = json!({
        "cookie":"SAPISID=synthetic", "playback_cookie":"# Netscape HTTP Cookie File\n",
        "authuser":authuser, "delegated_session_id":null, "data_sync_id":data_sync_id,
        "client_version":"test"
    });
    Arc::new(serde_json::from_value(data).unwrap())
}

/// An artist page whose menu offers Share and "Hide artist recommendations", as the web's does.
pub(super) fn artist_with_recommendations(visitor: &str) -> Value {
    json!({
        "responseContext":{"visitorData":visitor},
        "header":{"musicImmersiveHeaderRenderer":{
            "title":{"runs":[{"text":"Artist"}]},
            "menu":{"menuRenderer":{"items":[
                {"menuNavigationItemRenderer":{"text":{"runs":[{"text":"Share"}]},"icon":{"iconType":"SHARE"}}},
                {"toggleMenuServiceItemRenderer":{
                    "defaultText":{"runs":[{"text":"Hide artist recommendations"}]},
                    "defaultIcon":{"iconType":"VISIBILITY_OFF"},
                    "defaultServiceEndpoint":{"feedbackEndpoint":{"feedbackToken":"hide-token_1"}},
                    "toggledText":{"runs":[{"text":"Unhide artist recommendations"}]},
                    "toggledIcon":{"iconType":"VISIBILITY"},
                    "toggledServiceEndpoint":{"feedbackEndpoint":{"feedbackToken":"unhide-token_2"}}
                }}
            ]}}
        }},
        "contents":[]
    })
}

pub(super) fn continued_page(visitor: Value, token: &str) -> Value {
    json!({
        "responseContext":{"visitorData":visitor},
        "continuationContents":{"sectionListContinuation":{
            "contents":[{"musicCarouselShelfRenderer":{
                "header":{"musicCarouselShelfBasicHeaderRenderer":{"title":{"simpleText":"More"}}},
                "contents":[{"musicTwoRowItemRenderer":{
                    "title":{"simpleText":"A collection"},
                    "navigationEndpoint":{"browseEndpoint":{"browseId":"VLcollection"}}
                }}],
                "continuations":[{"nextContinuationData":{"continuation":"shelf-token"}}]
            }}],
            "continuations":[{"nextContinuationData":{"continuation":token}}]
        }}
    })
}

/// A library page shaped like the web's: chips and a sort menu above a grid.
pub(crate) fn library_page(categories: &[(&str, &str)], selected: Option<&str>) -> Value {
    let browse = |id: &str| {
        json!({"commandExecutorCommand":{"commands":[
            {"browseEndpoint":{"browseId":id}},
            {"musicLibraryPersistLaunchNavigationCommand":{"command":{"browseEndpoint":{"browseId":id}}}}
        ]}})
    };
    let mut chips = Vec::new();
    if selected.is_some() {
        chips.push(json!({"chipCloudChipRenderer":{
            "icon":{"iconType":"CLOSE"},"isSelected":true,
            "navigationEndpoint":browse("FEmusic_library_landing"),
            "onDeselectedCommand":browse("FEmusic_library_landing")
        }}));
    }
    for &(label, id) in categories {
        if selected.is_some_and(|selected| selected != label) {
            continue;
        }
        chips.push(json!({"chipCloudChipRenderer":{
            "text":{"runs":[{"text":label}]},
            "isSelected":selected == Some(label),
            "navigationEndpoint":browse(id),
            "onDeselectedCommand":browse("FEmusic_library_landing")
        }}));
    }
    let option = |label: &str, token: &str| {
        json!({"musicMultiSelectMenuItemRenderer":{
            "title":{"runs":[{"text":label}]},
            "selectedCommand":{"commandExecutorCommand":{"commands":[
                {"musicCheckboxFormItemMutatedCommand":{"newCheckedState":true}},
                {"browseSectionListReloadEndpoint":{"continuation":{"reloadContinuationData":{"continuation":token}}}}
            ]}}
        }})
    };
    json!({"responseContext":{"visitorData":"visitor"},"contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{
        "header":{"musicSideAlignedItemRenderer":{
            "startItems":[{"chipCloudRenderer":{"chips":chips}}],
            "endItems":[{"musicSortFilterButtonRenderer":{
                "title":{"runs":[{"text":"Recently saved"}]},
                "menu":{"musicMultiSelectMenuRenderer":{"options":[
                    option("Recent activity", "activity-token"),
                    option("Recently saved", "saved-token")
                ]}}
            }}]
        }},
        "contents":[{"gridRenderer":{"items":[{"musicTwoRowItemRenderer":{
            "title":{"runs":[{"text":"Liked Music"}]},
            "subtitle":{"runs":[{"text":"Auto playlist"}]},
            "navigationEndpoint":{"browseEndpoint":{"browseId":"VLLM"}}
        }}],"itemSize":"COLLECTION_STYLE_ITEM_SIZE_SMALL"}}]
    }}}}]}}})
}

pub(crate) fn podcast_reload_fixture(sort: &str, selected: bool) -> Value {
    let reload = |token: &str| {
        json!({
            "browseSectionListReloadEndpoint":{
                "targetId":"browse-feedMPSPPLshow",
                "continuation":{"reloadContinuationData":{"continuation":token}}
            }
        })
    };
    json!({"continuationContents":{"sectionListContinuation":{
        "header":{"chipCloudRenderer":{"chips":[
            {"chipCloudChipRenderer":{
                "text":{"simpleText":sort},
                "navigationEndpoint":{"openPopupAction":{"popup":{"menuPopupRenderer":{"items":[
                    {"menuNavigationItemRenderer":{
                        "text":{"runs":[{"text":sort}]},
                        "navigationEndpoint":reload("oldest")
                    }}
                ]}}}}
            }},
            {"chipCloudChipRenderer":{
                "text":{"simpleText":"In progress"},
                "isSelected":selected,
                "navigationEndpoint":reload("apply-filter"),
                "onDeselectedCommand":reload("clear-filter")
            }}
        ]}}
    },
    "musicShelfContinuation":{"contents":[
        {"messageRenderer":{"text":{"runs":[{"text":"No episodes match the filters you applied."}]}}}
    ]}}})
}

/// Signed-out responses captured from music.youtube.com, trimmed to a few rows.
pub(super) fn chart_fixture(name: &str) -> Value {
    serde_json::from_str(match name {
        "charts" => include_str!("../fixtures/charts/charts.json"),
        "chart_playlist" => include_str!("../fixtures/charts/chart_playlist.json"),
        _ => panic!("no chart fixture named {name}"),
    })
    .unwrap()
}

#[track_caller]
pub(super) fn parsed_track(row: &Value) -> Track {
    let Some(Item::Track(track)) = parse_item(row) else {
        panic!("expected a track")
    };
    Arc::unwrap_or_clone(track)
}

pub(super) fn navigation(title: &str, params: &str) -> Value {
    json!({"musicNavigationButtonRenderer":{
        "buttonText":{"runs":[{"text":title}]},
        "clickCommand":{"browseEndpoint":{
            "browseId":"FEmusic_moods_and_genres_category",
            "params":params
        }}
    }})
}
