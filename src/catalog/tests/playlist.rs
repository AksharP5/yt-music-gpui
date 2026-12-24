use super::*;
use crate::catalog::{
    json::SECONDARY_SECTIONS,
    playlist::{parse_playlist_suggestions, playlist_header_playback},
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};

#[test]
fn playlist_order_evidence_uses_the_final_acknowledged_prefix() {
    // From 2,0,1: moving 0 before 1, then 1 before 2, ends at 1,2,0.
    // Replaying both commands on that final order would incorrectly produce 0,1,2.
    let order = playlist_page(&["1", "2", "0"], false);
    assert_eq!(playlist_order_visible(&order, &order), Some(true));
    assert_eq!(
        playlist_order_visible(&playlist_page(&["2", "0", "1"], false), &order),
        Some(false)
    );
    let order = playlist_page(&["450", "0", "1", "2"], false);
    for (occurrences, partial, expected) in [
        // The moved row must lead the known prefix.
        (&["0", "1"][..], true, Some(false)),
        // A matching short prefix stays inconclusive, even with unrelated rows.
        (&["450", "0"], true, None),
        (&["999", "450", "0"], true, None),
        (&["999", "450", "0", "1", "2"], false, Some(true)),
        (&["450", "0", "1", "2", "450"], false, Some(false)),
        (&["998", "999"], true, None),
    ] {
        let page = playlist_page(occurrences, partial);
        assert_eq!(
            playlist_order_visible(&page, &order),
            expected,
            "{occurrences:?}"
        );
    }
}

#[test]
fn playlist_metadata_waits_for_the_edited_occurrences_without_scanning_the_tail() {
    let old = ["old".into()];
    let new = ["new".into()];
    let tail = ["tail-occurrence".into()];
    let already_gone_and_old = ["already-gone".into(), "old".into()];
    for (occurrences, partial, additions, removals, expected) in [
        (&["old"][..], false, &[][..], &old[..], false),
        (&["old"], false, &[], &already_gone_and_old, false),
        (&["old"], false, &new, &[], false),
        (&[], false, &[], &old, true),
        (&["old"], true, &tail, &[], true),
        (&["old"], true, &[], &old, false),
        (&["new"], true, &new, &[], true),
    ] {
        let page = playlist_page(occurrences, partial);
        assert_eq!(
            playlist_metadata_visible(&page, additions, removals),
            expected,
            "{occurrences:?}, partial={partial}, additions={additions:?}, removals={removals:?}"
        );
    }
}

#[test]
fn playlist_pagination_is_independent_of_recommendation_tokens() {
    let row = json!({"musicResponsiveListItemRenderer":{
        "title":{"simpleText":"A song"},"playlistItemData":{"videoId":"abcdefghijk"}
    }});
    for token in [None, Some("playlist-tail")] {
        let mut shelf = json!({"contents":[row]});
        let mut continued = shelf.clone();
        if let Some(token) = token {
            shelf["contents"]
                .as_array_mut()
                .unwrap()
                .push(json!({"continuationItemRenderer":{
                    "continuationEndpoint":{"continuationCommand":{"token":token}}
                }}));
            continued["continuations"] = json!([{"nextContinuationData":{"continuation":token}}]);
        }
        let more = parse_page(
            &json!({"continuationContents":{"musicPlaylistShelfContinuation":continued}}),
            "More",
        )
        .unwrap();
        assert_eq!(more.continuation.as_ref().map(Continuation::token), token);
        assert_eq!(more.tracks().len(), 1);
        for other in [
            Value::Null,
            json!([]),
            json!([{"nextContinuationData":{"continuation":"recommendations"}}]),
        ] {
            let initial = parse_page(
                &json!({"contents":{"twoColumnBrowseResultsRenderer":{
                    "secondaryContents":{"sectionListRenderer":{
                        "contents":[{"musicPlaylistShelfRenderer":shelf}],"continuations":other
                    }}
                }}}),
                "Playlist",
            )
            .unwrap();
            assert_eq!(initial.tracks(), more.tracks());
            assert_eq!(
                initial.continuation.as_ref().map(Continuation::token),
                token
            );
        }
    }
}

#[test]
fn greyed_out_playlist_songs_stay_visible_but_out_of_queues() -> Result<()> {
    let response: Value = serde_json::from_str(include_str!(
        "../../fixtures/playlists/unavailable-song.json"
    ))?;
    let page = parse_page(&response, "Playlist")?;
    let rows: Vec<_> = page.shelves.iter().flat_map(|shelf| &shelf.items).collect();
    let [Item::Track(available), Item::Track(greyed)] = rows[..] else {
        panic!("expected two song rows");
    };
    assert!(!available.details.unavailable);
    assert_eq!(greyed.title, "Since U Been Gone (Official Video)");
    assert!(greyed.details.unavailable);
    assert_eq!(
        page.tracks().iter().map(|t| &t.id).collect::<Vec<_>>(),
        [&available.id]
    );
    assert_eq!(page.track_index(0), Some(0));
    assert_eq!(page.track_index(1), None);
    Ok(())
}

#[test]
fn sorted_playlists_keep_both_song_and_related_continuations() -> Result<()> {
    let response = json!({
        "header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Playlist"}}},
        "continuationContents":{"sectionListContinuation":{
            "contents":[{"musicPlaylistShelfRenderer":{"contents":[{
                "continuationItemRenderer":{"continuationEndpoint":{
                    "continuationCommand":{"token":"songs"}
                }}
            }]}}],
            "continuations":[{"nextContinuationData":{"continuation":"related"}}]
        }}
    });
    let page = bind_first_page(&Catalog::new()?, &response, "Playlist")?;
    assert_eq!(page.continuation.unwrap().token(), "songs");
    let related = page.header.unwrap().related_playlists;
    assert_eq!(related.context("missing related seed")?.token(), "related");
    Ok(())
}

#[test]
fn public_playlist_related_shelf_is_separate_from_song_pagination() -> Result<()> {
    let seed: Value =
        serde_json::from_str(include_str!("../../fixtures/playlists/related-seed.json"))?;
    let response: Value =
        serde_json::from_str(include_str!("../../fixtures/playlists/related-shelf.json"))?;
    let catalog = Catalog::new()?;
    let page = catalog.bind_page(parse_page(&seed, "Playlist")?, &seed, None)?;
    assert_eq!(page.title, "Mellow Pop Classics");
    assert!(!page.editable);
    assert_eq!(page.tracks().len(), 1);
    assert!(page.continuation.is_none());
    let header = page.header.context("missing playlist header")?;
    assert!(header.suggestions.is_none());
    let token = header.related_playlists.context("missing related seed")?;
    token.require_session(None)?;
    let batch = parse_playlist_suggestions(
        &response,
        "RDCLAK5uy_nDL8KeBrUagwyISwNmyEiSfYgz1gVCesg",
        &token,
    )?;
    assert!(batch.tracks.is_empty());
    let shelves = batch.related.context("missing related playlists")?;
    assert_eq!(shelves.len(), 1);
    assert_eq!(shelves[0].title, "Related playlists");
    assert_eq!(shelves[0].layout, ShelfLayout::Cards);
    assert_eq!(shelves[0].items.len(), 2);
    assert!(
        shelves[0]
            .items
            .iter()
            .all(|item| item.id().starts_with("VL"))
    );
    Ok(())
}

fn playlist_suggestions_seed() -> Value {
    json!({
        "responseContext":{"visitorData":"synthetic-visitor"},
        "contents":{"twoColumnBrowseResultsRenderer":{
            "tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[{
                "musicEditablePlaylistDetailHeaderRenderer":{
                    "playlistId":"PLsynthetic",
                    "header":{"musicResponsiveHeaderRenderer":{
                        "title":{"simpleText":"Synthetic playlist"},
                        "secondSubtitle":{"simpleText":"1 song"}
                    }}
                }
            }]}}}}],
            "secondaryContents":{"sectionListRenderer":{
                "contents":[{"musicPlaylistShelfRenderer":{
                    "contents":[
                        {"musicResponsiveListItemRenderer":{
                            "playlistItemData":{"videoId":"aaaaaaaaaaa"},
                            "title":{"simpleText":"Playlist song"}
                        }},
                        {"continuationItemRenderer":{"continuationEndpoint":{
                            "continuationCommand":{"token":"playlist-tail"}
                        }}}
                    ]
                }}],
                "continuations":[{"nextContinuationData":{"continuation":"suggestions-seed"}}]
            }}
        }}
    })
}

fn suggestion_row(video_id: &str, target: &str, actions: Value) -> Value {
    json!({"musicResponsiveListItemRenderer":{
        "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{
            "text":{"runs":[{"text":"Synthetic suggestion","navigationEndpoint":{
                "watchEndpoint":{"videoId":video_id}
            }}]}
        }}],
        "fixedColumns":[
            {"musicResponsiveListItemFixedColumnRenderer":{"text":{"simpleText":"3:21"}}},
            {"musicResponsiveListItemFixedColumnRenderer":{"button":{"buttonRenderer":{
                "command":{"playlistEditEndpoint":{"playlistId":target,"actions":actions}}
            }}}}
        ]
    }})
}

fn suggestion_shelf() -> Value {
    let mut contents = (0..7)
        .map(|index| {
            let id = format!("song{index:07}");
            suggestion_row(
                &id,
                "PLsynthetic",
                json!([{"action":"ACTION_ADD_VIDEO","addedVideoId":id}]),
            )
        })
        .collect::<Vec<_>>();
    // A row nested in an Add response command is not another recommendation.
    contents[0]["musicResponsiveListItemRenderer"]["fixedColumns"][1]["musicResponsiveListItemFixedColumnRenderer"]
        ["button"]["buttonRenderer"]["command"]["onAddCommands"] = json!([{"appendContinuationItemsAction":{
        "continuationItems":[suggestion_row("bbbbbbbbbbb", "PLsynthetic", json!([]))]
    }}]);
    json!({
        "title":{"simpleText":"Suggestions"},
        "contents":contents,
        "autoReloadWhenEmpty":true,
        "continuations":[{"reloadContinuationData":{"continuation":"suggestions-reload"}}]
    })
}

#[test]
fn playlist_suggestions_keep_tracks_count_and_play_all_separate() {
    let catalog = Catalog::new().unwrap();
    let response = playlist_suggestions_seed();
    let page = bind_first_page(&catalog, &response, "Playlist").unwrap();
    let header = page.header.as_ref().unwrap();
    let seed = header.suggestions.as_ref().unwrap();
    assert_eq!(seed.token(), "suggestions-seed");
    assert_eq!(page.continuation.as_ref().unwrap().token(), "playlist-tail");

    let response = json!({"continuationContents":{"sectionListContinuation":{
        "contents":[
            {"musicShelfRenderer":suggestion_shelf()},
            {"musicCarouselShelfRenderer":{
                "header":{"musicCarouselShelfBasicHeaderRenderer":{
                    "title":{"simpleText":"Related playlists"}
                }},
                "contents":[{"musicTwoRowItemRenderer":{
                    "title":{"simpleText":"Synthetic related playlist"},
                    "navigationEndpoint":{"browseEndpoint":{"browseId":"VLPLrelated"}}
                }}]
            }}
        ]
    }}});
    let suggestions = parse_playlist_suggestions(&response, "VLPLsynthetic", seed).unwrap();
    assert_eq!(suggestions.tracks.len(), 7);
    assert_eq!(suggestions.tracks[0].track.id, "song0000000");
    assert!(suggestions.tracks.iter().all(|row| row.addable));
    assert!(suggestions.auto_reload_when_empty);
    assert_eq!(suggestions.related.unwrap()[0].items[0].id(), "VLPLrelated");
    let reload = suggestions.reload.unwrap();
    assert_eq!(reload.token(), "suggestions-reload");

    let mut refresh = suggestion_shelf();
    refresh["continuations"][0]["reloadContinuationData"]["continuation"] =
        json!("suggestions-next");
    let response = json!({"continuationContents":{"musicShelfContinuation":refresh}});
    let refreshed = parse_playlist_suggestions(&response, "PLsynthetic", &reload).unwrap();
    assert_eq!(refreshed.tracks.len(), 7);
    assert!(refreshed.related.is_none());
    assert_eq!(refreshed.reload.unwrap().token(), "suggestions-next");

    assert_eq!(header.track_count(), Some("1 song"));
    assert_eq!(page.shelves.len(), 1);
    assert_eq!(page.tracks()[0].id, "aaaaaaaaaaa");
    let mut queue = crate::library::Queue::default();
    let (mut worker, _events) = crate::queue_source::Worker::start();
    worker.replace_queue(
        &mut queue,
        &page,
        0,
        crate::queue_source::PageRequest::Collection("VLPLsynthetic".into()),
        None,
    );
    assert_eq!(queue.tracks.len(), 1);
    assert_eq!(queue.tracks[0].id, "aaaaaaaaaaa");
}

#[test]
fn an_empty_playlist_can_offer_suggestions_without_a_track_continuation() {
    let catalog = Catalog::new().unwrap();
    let mut response = playlist_suggestions_seed();
    response.pointer_mut(SECONDARY_SECTIONS).unwrap()["contents"] = json!([]);
    let page = bind_first_page(&catalog, &response, "Playlist").unwrap();
    assert!(page.tracks().is_empty());
    assert!(page.continuation.is_none());
    assert!(page.header.unwrap().suggestions.is_some());

    response.pointer_mut(SECONDARY_SECTIONS).unwrap()["continuations"][0]["nextContinuationData"]
        ["continuation"] = json!("invalid seed");
    let page = bind_first_page(&catalog, &response, "Playlist").unwrap();
    assert!(page.header.unwrap().suggestions.is_none());
}

#[test]
fn a_noneditable_playlist_does_not_offer_suggestions() {
    let catalog = Catalog::new().unwrap();
    let mut response = playlist_suggestions_seed();
    response["contents"]["twoColumnBrowseResultsRenderer"]["tabs"][0]["tabRenderer"]["content"]["sectionListRenderer"]
        ["contents"][0] = json!({"musicResponsiveHeaderRenderer":{
        "title":{"simpleText":"Someone else's playlist"}
    }});
    let page = bind_first_page(&catalog, &response, "Playlist").unwrap();
    assert!(!page.editable);
    assert!(page.header.unwrap().suggestions.is_none());
}

#[test]
fn invalid_suggestion_add_actions_keep_the_rows_playable() {
    let id = "song0000000";
    let add = json!({"action":"ACTION_ADD_VIDEO","addedVideoId":id});
    let remove = json!({"action":"ACTION_REMOVE_VIDEO","removedVideoId":id});
    let mut shelf = suggestion_shelf();
    shelf["contents"] = json!([
        suggestion_row(id, "VLPLsynthetic", json!([add])),
        suggestion_row(id, "PLwrong", json!([add])),
        suggestion_row(
            id,
            "PLsynthetic",
            json!([{"action":"ACTION_ADD_VIDEO","addedVideoId":"bbbbbbbbbbb"}])
        ),
        suggestion_row(id, "PLsynthetic", json!([remove])),
        suggestion_row(id, "PLsynthetic", json!([add, remove])),
        suggestion_row(id, "PLsynthetic", json!([]))
    ]);
    let response = json!({"continuationContents":{"musicShelfContinuation":shelf}});
    let parsed =
        parse_playlist_suggestions(&response, "PLsynthetic", &Continuation::new("seed")).unwrap();
    assert!(parsed.tracks.iter().all(|row| row.track.id == id));
    assert_eq!(
        parsed
            .tracks
            .iter()
            .map(|row| row.addable)
            .collect::<Vec<_>>(),
        [true, false, false, false, false, false]
    );
}

#[test]
fn suggestion_continuations_keep_the_originating_session_and_visitor() {
    let session = synthetic_session("2", "synthetic-account||");
    let catalog = Catalog::with_session(Some(session.clone())).unwrap();
    let response = playlist_suggestions_seed();
    let seed = bind_first_page(&catalog, &response, "Playlist")
        .unwrap()
        .header
        .unwrap()
        .suggestions
        .unwrap();
    let response = json!({
        "responseContext":{"visitorData":"new-visitor"},
        "continuationContents":{"musicShelfContinuation":suggestion_shelf()}
    });
    let reload = parse_playlist_suggestions(&response, "PLsynthetic", &seed)
        .unwrap()
        .reload
        .unwrap();
    let replacement = catalog.for_session(Some(Arc::new((*session).clone())));
    let signed_out = catalog.for_session(None);
    for continuation in [&seed, &reload] {
        let request = catalog
            .page_request("browse", json!({}), Some(continuation))
            .unwrap()
            .build()
            .unwrap();
        let visitor = &request.headers()["X-Goog-Visitor-Id"];
        assert_eq!(visitor, "synthetic-visitor");
        assert!(visitor.is_sensitive());
        for other in [&replacement, &signed_out] {
            let error = other
                .page_request("browse", json!({}), Some(continuation))
                .err()
                .unwrap();
            assert!(error.to_string().contains("account changed"));
        }
    }
}

#[test]
fn playlist_header_uses_the_play_command_bound_to_its_shuffle_toggle() {
    let entity = |key: &str, command: Value| {
        json!({
            "entityKey":key,"payload":{"commandEntity":{"command":command}}
        })
    };
    let change = |params: &str| {
        json!({"entityUpdateCommand":{"entityBatchUpdate":{"mutations":[
            entity("unrelated", json!({"watchPlaylistEndpoint":{"playlistId":"PLwrong"}})),
            entity("play", json!({"watchPlaylistEndpoint":{"playlistId":"PLplaylist","params":params}}))
        ]}}})
    };
    let mut header = json!({"buttons":[
        {"musicPlayButtonRenderer":{"onTapCommandEntityKey":"play"}},
        {"toggleButtonRenderer":{
            "defaultIcon":{"iconType":"MUSIC_SHUFFLE"},
            "isToggled":false,
            "defaultServiceEndpoint":{"commandExecutorCommand":{"commands":[
                {"executeEntityCommand":{"commandEntityKey":"shuffle"}}
            ]}}
        }}
    ]});
    let data = json!({"frameworkUpdates":{"entityBatchUpdate":{"mutations":[
        entity("play", json!({"watchEndpoint":{"videoId":"abcdefghijk","playlistId":"PLplaylist"}})),
        entity("shuffle", change("shuffled"))
    ]}}});

    let (shuffled, play, shuffle) = playlist_header_playback(&data, &header).unwrap();
    assert!(!shuffled);
    assert_eq!(play.request()["videoId"], "abcdefghijk");
    assert_eq!(shuffle.request()["playlistId"], "PLplaylist");
    assert_eq!(shuffle.request()["params"], "shuffled");

    header["buttons"][0]["musicPlayButtonRenderer"]["onTapCommandEntityKey"] = json!("wrong");
    assert!(playlist_header_playback(&data, &header).is_none());
}

#[test]
fn playlist_sort_and_owner_come_from_the_captured_chart_page() {
    // A signed-out chart playlist captured from music.youtube.com.
    let data: Value =
        serde_json::from_str(include_str!("../../fixtures/charts/chart_playlist.json")).unwrap();
    let page = parse_page(&data, "Chart").unwrap();
    let header = page.header.as_ref().unwrap();
    assert_eq!(header.owner, "YouTube Charts");
    assert!(
        header
            .owner_thumbnail
            .as_deref()
            .is_some_and(|url| url.starts_with("https://yt3.ggpht.com/"))
    );
    let sort = page
        .playlist_sort
        .iter()
        .map(|choice| (choice.label.as_str(), choice.selected))
        .collect::<Vec<_>>();
    assert_eq!(
        sort,
        [
            ("Top voted", false),
            ("Default ordering", true),
            ("Newest first", false),
            ("Oldest first", false),
            ("Title", false),
            ("Artist", false),
            ("Album", false),
        ]
    );
    // Each option reloads through the command entity its item names.
    let tokens = page
        .playlist_sort
        .iter()
        .map(|choice| choice.reload.as_ref().unwrap().token())
        .collect::<HashSet<_>>();
    assert_eq!(tokens.len(), sort.len());
    assert!(tokens.iter().all(|token| token.starts_with("4qmFsgI")));
    assert!(
        parse_page(&json!({"contents":[]}), "Album")
            .unwrap()
            .playlist_sort
            .is_empty()
    );
}
