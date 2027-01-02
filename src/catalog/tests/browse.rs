use super::*;
use crate::catalog::items::collection_details;
use anyhow::{Context, Result};
use serde_json::json;

#[test]
fn page_heroes_use_the_page_header_and_never_a_song_cover() {
    for renderer in [
        "musicResponsiveHeaderRenderer",
        "musicDetailHeaderRenderer",
        "musicImmersiveHeaderRenderer",
    ] {
        let response = json!({
            "header": {renderer: {
                "title":{"simpleText":"Collection"},
                "straplineTextOne":{"simpleText":"Artist"},
                "subtitle":{"runs":[{"text":"Album"},{"text":" • 2026"}]},
                "secondSubtitle":{"simpleText":"10 songs"},
                "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{
                    "url":"https://lh3.googleusercontent.com/collection","width":360,"height":360
                }]}}}
            }},
            "contents":[]
        });
        let page = parse_page(&response, "Fallback").unwrap();
        assert_eq!(page.title, "Collection");
        let header = page.header.unwrap();
        assert_eq!(
            header.thumbnail.as_deref(),
            Some("https://lh3.googleusercontent.com/collection")
        );
        assert_eq!(header.subtitle, "Album • 2026");
        assert_eq!(header.stats, "10 songs");
        assert!(matches!(&header.artist[..], [CreditRun::Plain(artist)] if artist == "Artist"));
    }
    let page = parse_page(
        &json!({"contents":[{"musicShelfRenderer":{"contents":[{
            "musicResponsiveListItemRenderer":{
                "title":{"simpleText":"Song"},
                "playlistItemData":{"videoId":"abcdefghijk"},
                "thumbnail":{"thumbnails":[{"url":"https://i.ytimg.com/song","width":360}]}
            }
        }]}}]}),
        "Playlist",
    )
    .unwrap();
    assert_eq!(
        page.tracks()[0].thumbnail.as_deref(),
        Some("https://i.ytimg.com/song")
    );
    assert!(page.header.is_none());
}

#[test]
fn album_description_keeps_its_attribution_links() -> Result<()> {
    let response = json!({
        "contents":{"twoColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[
            {"musicResponsiveHeaderRenderer":{
                "title":{"runs":[{"text":"Thriller"}]},
                "description":{"musicDescriptionShelfRenderer":{"description":{"runs":[
                    {"text":"Thriller is an album.\n\nFrom Wikipedia ("},
                    {"text":"https://en.wikipedia.org/wiki/Thrille...","navigationEndpoint":{"urlEndpoint":{"url":"https://en.wikipedia.org/wiki/Thriller_(album)"}}},
                    {"text":")"}
                ]}}}
            }}
        ]}}}}]}}
    });
    let page = parse_page(&response, "Album")?;
    let header = page.header.context("missing album header")?;
    let links: Vec<_> = header
        .description_links
        .iter()
        .map(|(range, url)| (page.description.get(range.clone()), url.as_str()))
        .collect();
    assert_eq!(
        links,
        [(
            Some("https://en.wikipedia.org/wiki/Thrille..."),
            "https://en.wikipedia.org/wiki/Thriller_(album)"
        )]
    );
    Ok(())
}

#[test]
fn album_rows_inherit_artist_and_cover_before_reaching_the_queue() {
    let response = json!({
        "contents":{"twoColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[
            {"musicResponsiveHeaderRenderer":{
                "title":{"runs":[{"text":"A LA SALA"}]},
                "subtitle":{"runs":[{"text":"Album"},{"text":" • "},{"text":"2024"}]},
                "straplineTextOne":{"runs":[{"text":"Khruangbin","navigationEndpoint":{"browseEndpoint":{"browseId":"UCu_artist"}}}]},
                "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{"url":"https://lh3.googleusercontent.com/album=w544-h544-l90-rj","width":544,"height":544}]}}}
            }},
            {"musicPlaylistShelfRenderer":{"contents":[{"musicResponsiveListItemRenderer":{
                "playlistItemData":{"videoId":"csILUDfmtqM"},
                "flexColumns":[
                    {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Hold Me Up (Thank You)","navigationEndpoint":{"watchEndpoint":{"videoId":"csILUDfmtqM"}}}]}}},
                    {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"171K plays"}]}}}
                ],
                "fixedColumns":[{"musicResponsiveListItemFixedColumnRenderer":{"text":{"simpleText":"3:52"}}}],
                "menu":{"menuRenderer":{"items":[{"menuNavigationItemRenderer":{
                    "text":{"runs":[{"text":"Go to artist"}]},"icon":{"iconType":"ARTIST"},
                    "navigationEndpoint":{"browseEndpoint":{"browseId":"UCu_artist"}}
                }}]}}
            }}],"continuations":[{"nextContinuationData":{"continuation":"album-tail"}}]}}
        ]}}}}]}}
    });
    let page = parse_page(&response, "Album").unwrap();
    let track = &page.tracks()[0];
    assert_eq!(track.artist, "Khruangbin");
    assert_eq!(track.details.artist_id.as_deref(), Some("UCu_artist"));
    assert_eq!(track.details.plays.as_deref(), Some("171K plays"));
    assert_eq!(track.album.as_deref(), Some("A LA SALA"));
    assert_eq!(track.duration, Some(232));
    assert_eq!(
        track.thumbnail.as_deref(),
        Some("https://lh3.googleusercontent.com/album=w544-h544-l90-rj")
    );
    let catalog = Catalog::new().unwrap();
    let mut tail = parse_page(&json!({"contents":[{"musicPlaylistShelfRenderer":{"contents":[{
        "musicResponsiveListItemRenderer":{"playlistItemData":{"videoId":"abcdefghijk"},"title":{"simpleText":"Tail song"}}
    }]}}]}), "More music").unwrap();
    tail = catalog
        .bind_page(tail, &json!({}), page.continuation.as_ref())
        .unwrap();
    assert_eq!(tail.tracks()[0].artist, "Khruangbin");
    assert_eq!(tail.tracks()[0].thumbnail, track.thumbnail);
}

#[test]
fn uploaded_songs_offer_no_credits() {
    let credits = |kind: &str| {
        let watch = json!({
            "videoId":"abcdefghijk",
            "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":kind}}
        });
        parsed_track(&json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":"abcdefghijk"},
            "title":{"runs":[{"text":"Song","navigationEndpoint":{"watchEndpoint":watch}}]}
        }}))
        .credits_id()
    };
    assert_eq!(credits("MUSIC_VIDEO_TYPE_PRIVATELY_OWNED_TRACK"), None);
    assert_eq!(
        credits("MUSIC_VIDEO_TYPE_ATV").as_deref(),
        Some("MPTCabcdefghijk")
    );
}

#[test]
fn signed_out_album_rows_play_the_song_their_credits_name() {
    let row = |id: &str, kind: &str, credits: Option<&str>| {
        json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":id},
            "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{
                "text":"Within","navigationEndpoint":{"watchEndpoint":{
                    "videoId":id,"playlistId":"OLAK5uy_album",
                    "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":kind}}
                }}
            }]}}}],
            "menu":{"menuRenderer":{"items":credits.map(|id| json!({"menuNavigationItemRenderer":{
                "navigationEndpoint":{"browseEndpoint":{"browseId":format!("MPTC{id}")}}
            }})).into_iter().collect::<Vec<_>>()}}
        }})
    };
    let response = json!({"contents":[{"musicPlaylistShelfRenderer":{"contents":[
        row("WLa3JlGANuU", "MUSIC_VIDEO_TYPE_OMV", Some("iNjGNNoUjkk")),
        row("khnokW3Mw24", "MUSIC_VIDEO_TYPE_ATV", Some("khnokW3Mw24")),
        row("diIFhc_Kzng", "MUSIC_VIDEO_TYPE_OMV", None)
    ]}}]});
    let page = parse_page(&response, "Album").unwrap();
    let page = Catalog::new()
        .unwrap()
        .bind_page(page, &json!({}), None)
        .unwrap();
    let tracks = page.tracks();
    let ids: Vec<_> = tracks.iter().map(|track| track.id.as_str()).collect();
    assert_eq!(ids, ["iNjGNNoUjkk", "khnokW3Mw24", "diIFhc_Kzng"]);
    let video = tracks[0].version(true);
    assert_eq!(video.id, "WLa3JlGANuU");
    assert!(
        tracks[0].matches_playback(video),
        "the row stays marked while its video plays"
    );
}

#[test]
fn a_song_on_a_compilation_keeps_its_own_artist_without_a_link() {
    let row = |id: &str, column: serde_json::Value| {
        json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":id},
            "flexColumns":[
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Beauty and the Beast"}]}}},
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[column]}}}
            ]
        }})
    };
    let response = json!({"contents":[
        {"musicResponsiveHeaderRenderer":{
            "title":{"runs":[{"text":"Beauty and the Beast"}]},
            "subtitle":{"runs":[{"text":"Album"},{"text":" • "},{"text":"2010"}]},
            "straplineTextOne":{"runs":[{"text":"Disney","navigationEndpoint":{"browseEndpoint":{"browseId":"UCu_album"}}}]}
        }},
        {"musicPlaylistShelfRenderer":{"contents":[
            row("csILUDfmtqM", json!({"text":"Jordin Sparks"})),
            row("abcdefghijk", json!({"text":"8.8M plays"}))
        ]}}
    ]});
    let tracks = parse_page(&response, "Album").unwrap().tracks();
    assert_eq!(tracks[0].artist, "Jordin Sparks");
    assert_eq!(tracks[0].details.artist_id, None, "not a link to Disney");
    assert_eq!(tracks[1].artist, "Disney");
    assert_eq!(tracks[1].details.artist_id.as_deref(), Some("UCu_album"));
}

#[test]
fn artist_header_uses_issued_shuffle_mix_and_subscription_state() {
    let mut response = json!({"header":{"musicImmersiveHeaderRenderer":{
        "title":{"simpleText":"Artist"},
        "monthlyListenerCount":{"simpleText":"1.2M monthly listeners"},
        "playButton":{"buttonRenderer":{"icon":{"iconType":"MUSIC_SHUFFLE"},"navigationEndpoint":{"watchEndpoint":{
            "videoId":"abcdefghijk", "playlistId":"RDAOartist", "params":"wAEB8gECGAE%3D", "index":2
        }}}},
        "startRadioButton":{"buttonRenderer":{"icon":{"iconType":"MIX"},"navigationEndpoint":{"watchEndpoint":{
            "videoId":"lmnopqrstuv", "playlistId":"RDEMartist", "params":"wAEB"
        }}}},
        "subscriptionButton":{"subscribeButtonRenderer":{
            "channelId":"UCUDVBtnOQi4c7E8jebpjc9Q", "subscribed":false,
            "subscribedButtonText":{"simpleText":"Subscribed"},
            "unsubscribedButtonText":{"simpleText":"Subscribe"},
            "shortSubscriberCountText":{"simpleText":"7M"},
            "longSubscriberCountText":{"simpleText":"7M subscribers"}
        }}
    }},"contents":[]});
    for subscribed in [false, true] {
        response["header"]["musicImmersiveHeaderRenderer"]["subscriptionButton"]["subscribeButtonRenderer"]
            ["subscribed"] = json!(subscribed);
        let header = parse_page(&response, "Artist").unwrap().header.unwrap();
        assert_eq!(header.subtitle, "1.2M monthly listeners");
        assert_eq!(header.subscribed, Some(subscribed));
        assert_eq!(
            header.subscription_label,
            if subscribed {
                "Subscribed"
            } else {
                "Subscribe"
            }
        );
        assert_eq!(header.subscriber_count, "7M");
        let shuffle = header.shuffle.unwrap().request();
        assert_eq!(
            shuffle,
            json!({"videoId":"abcdefghijk", "playlistId":"RDAOartist", "params":"wAEB8gECGAE%3D", "index":2})
        );
        let mix = header.mix.unwrap().request();
        assert_eq!(mix["playlistId"], "RDEMartist");
        assert_eq!(mix["videoId"], "lmnopqrstuv");
    }
    let header = response["header"].take();
    response["frameworkUpdates"] = header;
    let header = parse_page(&response, "Artist").unwrap().header.unwrap();
    assert!(header.shuffle.is_none() && header.mix.is_none() && header.subscribed.is_none());
}

#[test]
fn artist_menu_offers_hiding_recommendations_only_with_valid_tokens() {
    let mut response = artist_with_recommendations("visitor");
    let toggle = |response: &Value| {
        parse_page(response, "Artist")
            .unwrap()
            .header
            .unwrap()
            .recommendations
    };
    let shown = toggle(&response).unwrap();
    assert!(!shown.hidden);
    let debug = format!("{shown:?}");
    assert!(!debug.contains("token"), "{debug}");

    let item = &mut response["header"]["musicImmersiveHeaderRenderer"]["menu"]["menuRenderer"]["items"]
        [1]["toggleMenuServiceItemRenderer"];
    item["isToggled"] = json!(true);
    assert!(toggle(&response).unwrap().hidden);

    for token in [json!(""), json!("token with spaces"), json!(7)] {
        let mut response = response.clone();
        response["header"]["musicImmersiveHeaderRenderer"]["menu"]["menuRenderer"]["items"][1]["toggleMenuServiceItemRenderer"]
            ["toggledServiceEndpoint"]["feedbackEndpoint"]["feedbackToken"] = token;
        assert!(toggle(&response).is_none());
    }
}

#[test]
fn album_header_keeps_explicit_badge_from_its_subtitle() {
    let page = parse_page(
        &json!({
            "header":{"musicResponsiveHeaderRenderer":{
                "title":{"simpleText":"Explicit album"},
                "subtitleBadge":[{"musicInlineBadgeRenderer":{"icon":{"iconType":"MUSIC_EXPLICIT_BADGE"}}}]
            }},
            "contents":[]
        }),
        "Album",
    )
    .unwrap();
    assert!(page.header.unwrap().collection.explicit);
}

#[test]
fn a_collaborative_playlist_names_its_owner() {
    let page = parse_page(
        &json!({
            "header":{"musicResponsiveHeaderRenderer":{
                "title":{"simpleText":"Shared playlist"},
                "facepile":{"avatarStackViewModel":{
                    "avatars":[{"avatarViewModel":{"image":{"sources":[{"url":"https://yt3.ggpht.com/owner"}]}}}],
                    "decoratedText":{"content":" "},
                    "rendererContext":{"accessibilityContext":{"label":"Playlist Owner  "}}
                }}
            }},
            "contents":[]
        }),
        "Playlist",
    )
    .unwrap();
    assert_eq!(page.header.unwrap().owner, "Playlist Owner");
}

#[test]
fn collection_header_keeps_save_state_and_distinct_issued_actions() {
    for saved in [false, true] {
        let page = parse_page(&json!({
            "header":{"musicResponsiveHeaderRenderer":{
                "title":{"simpleText":"Album"},
                "facepile":{"avatarStackViewModel":{"text":{"content":"YouTube Music"}}},
                "buttons":[
                    {"toggleButtonRenderer":{"defaultIcon":{"iconType":"BOOKMARK_BORDER"},"isToggled":saved}},
                    {"musicPlayButtonRenderer":{"playNavigationEndpoint":{"watchPlaylistEndpoint":{"playlistId":"OLAKalbum"}}}},
                    {"menuRenderer":{"items":[
                        {"menuNavigationItemRenderer":{"icon":{"iconType":"MUSIC_SHUFFLE"},"navigationEndpoint":{"watchPlaylistEndpoint":{"playlistId":"OLAKalbum","params":"shuffle%3D"}}}},
                        {"menuNavigationItemRenderer":{"icon":{"iconType":"MIX"},"navigationEndpoint":{"watchPlaylistEndpoint":{"playlistId":"RDmix","params":"mix%3D"}}}}
                    ]}}
                ]
            }},"contents":[]
        }), "Album").unwrap();
        let header = page.header.unwrap();
        assert_eq!(header.owner, "YouTube Music");
        let details = header.collection;
        assert_eq!(details.saved, Some(saved));
        assert_eq!(details.playlist_id.as_deref(), Some("OLAKalbum"));
        assert_eq!(
            details.play.as_ref().unwrap().request(),
            json!({"playlistId":"OLAKalbum"})
        );
        assert_eq!(
            details.shuffle.as_ref().unwrap().request(),
            json!({"playlistId":"OLAKalbum","params":"shuffle%3D"})
        );
        assert_eq!(
            details.mix.as_ref().unwrap().request(),
            json!({"playlistId":"RDmix","params":"mix%3D"})
        );
        let restored: CollectionDetails =
            serde_json::from_value(serde_json::to_value(details).unwrap()).unwrap();
        assert!(restored.play.is_none() && restored.shuffle.is_none() && restored.mix.is_none());
    }
}

#[test]
fn podcast_header_uses_the_save_buttons_library_id_without_a_play_button() {
    let page = parse_page(
        &json!({"header":{"musicResponsiveHeaderRenderer":{
        "title":{"simpleText":"Podcast"},
        "buttons":[{"toggleButtonRenderer":{
            "defaultIcon":{"iconType":"BOOKMARK_BORDER"}, "isToggled":false,
            "defaultServiceEndpoint":{"likeEndpoint":{"target":{"playlistId":"PLpodcast"}}}
        }}]
    }},"contents":[]}),
        "Podcast",
    )
    .unwrap();
    let details = page.header.unwrap().collection;
    assert_eq!(details.playlist_id.as_deref(), Some("PLpodcast"));
    assert_eq!(details.saved, Some(false));
    assert!(details.play.is_none());
}

#[test]
fn playlist_header_art_keeps_its_shape() {
    for (dims, wide) in [([544, 544], false), ([853, 479], true)] {
        let page = parse_page(
            &json!({"header":{"musicResponsiveHeaderRenderer":{
                "title":{"simpleText":"Disco Songs"},
                "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{
                    "url":"https://i.ytimg.com/art.jpg", "width":dims[0], "height":dims[1]
                }]}}}
            }},"contents":[]}),
            "Disco Songs",
        )
        .unwrap();
        assert_eq!(page.header.unwrap().wide_thumbnail, wide);
    }
}

#[test]
fn responsive_header_keeps_linked_artist_and_stats_on_separate_lines() {
    let page = parse_page(&json!({
        "header":{"musicResponsiveHeaderRenderer":{
            "title":{"simpleText":"An album"},
            "straplineTextOne":{"runs":[{"text":"The artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist", "params":"issued%3D"}}}]},
            "subtitle":{"simpleText":"Album • 2013"},
            "secondSubtitle":{"simpleText":"13 songs • 1 hour, 14 minutes"}
        }},
        "contents":[]
    }), "Album").unwrap();
    let header = page.header.unwrap();
    assert_eq!(header.subtitle, "Album • 2013");
    assert_eq!(header.stats, "13 songs • 1 hour, 14 minutes");
    let [CreditRun::Link(artist)] = &header.artist[..] else {
        panic!("expected linked artist");
    };
    assert_eq!(artist.title, "The artist");
    assert_eq!(artist.id, "UCartist");
    assert_eq!(artist.params.as_deref(), Some("issued%3D"));
}

#[test]
fn page_selection_keeps_duplicate_occurrences_across_mixed_shelves() {
    let ids = ["abcdefghijk", "lmnopqrstuv", "abcdefghijk", "00000000000"];
    let songs = ids.map(|id| responsive_song(id, "Song"));
    for gap in 0..=songs.len() {
        let mut mixed = vec![navigation("Chill", "filter%3D")];
        mixed.extend_from_slice(&songs[gap..]);
        let page = parse_page(
            &json!({"contents":{"sectionListRenderer":{"contents":[
                {"musicShelfRenderer":{"contents":&songs[..gap]}},
                {"itemSectionRenderer":{"contents":mixed}}
            ]}}}),
            "Mixed results",
        )
        .unwrap();
        let tracks = page.tracks();
        assert!(tracks.iter().map(|track| track.id.as_str()).eq(ids));
        assert_eq!(page.track_index(gap), None);
        assert_eq!(page.track_index(songs.len() + 1), None);
        for (index, id) in ids.iter().enumerate() {
            // The navigation tile occupies one page position and no queue position.
            let position = index + usize::from(index >= gap);
            let selected = page.track_index(position);
            assert_eq!(selected, Some(index), "row {position}, tile {gap}");
            let mut queue = crate::library::Queue::default();
            queue.replace(tracks.clone(), selected.unwrap());
            assert_eq!(&queue.current().unwrap().id, id);
            if let Some(next) = ids.get(index + 1) {
                assert!(queue.advance(crate::library::Repeat::Off, false));
                assert_eq!(&queue.current().unwrap().id, next);
            }
        }
    }
}

#[test]
fn artist_subscription_uses_its_header_channel_and_current_state() {
    let browse_id = "UCmMUZbaYdNH0bEd1PAlAqsA";
    let channel_id = "UCUDVBtnOQi4c7E8jebpjc9Q";
    for subscribed in [false, true] {
        let button = json!({"channelId":channel_id,"subscribed":subscribed});
        let mut response = json!({
            "header":{"musicImmersiveHeaderRenderer":{
                "title":{"simpleText":"Oasis"},
                "subscriptionButton":{"subscribeButtonRenderer":button}
            }},
            "contents":{"subscriptionButton":{"subscribeButtonRenderer":{
                "channelId":browse_id,"subscribed":!subscribed
            }}}
        });
        let subscription = ArtistSubscription::from_response(&response).unwrap();
        assert_eq!(subscription.channel_id, channel_id);
        assert_eq!(subscription.subscribed, subscribed);

        for row in [
            json!({"subscriptionButton":{"subscribeButtonRenderer":button}}),
            json!({"menu":{"menuRenderer":{"topLevelButtons":[{
                "subscribeButtonRenderer":button
            }]}}}),
        ] {
            assert_eq!(collection_details(&row, browse_id).saved, Some(subscribed));
        }
        response.as_object_mut().unwrap().remove("header");
        assert!(ArtistSubscription::from_response(&response).is_err());
    }
}

#[test]
fn profile_header_keeps_its_photo_and_subscription() {
    let channel_id = "UCSlnsQUBikORRV_P0W9pf2A";
    let mut response = json!({"header":{"musicVisualHeaderRenderer":{
        "title":{"runs":[{"text":"taylor swift lyrics"}]},
        "foregroundThumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[
            {"url":"https://yt3.googleusercontent.com/photo=w226","width":226,"height":226}
        ]}}},
        "subscriptionButton":{"subscribeButtonRenderer":{
            "channelId":channel_id, "subscribed":false,
            "unsubscribedButtonText":{"runs":[{"text":"Subscribe"}]},
            "subscribedButtonText":{"runs":[{"text":"Subscribed"}]},
            "shortSubscriberCountText":{"runs":[{"text":"21"}]}
        }}
    }},"contents":[]});
    let page = parse_page(&response, "").unwrap();
    assert_eq!(page.title, "taylor swift lyrics");
    let header = page.header.unwrap();
    assert!(header.profile);
    assert_eq!(
        header.thumbnail.as_deref(),
        Some("https://yt3.googleusercontent.com/photo=w226")
    );
    assert_eq!(header.subscribed, Some(false));
    assert_eq!(header.subscriber_count, "21");
    assert_eq!(header.banner, None);
    let subscription = ArtistSubscription::from_response(&response).unwrap();
    assert_eq!(subscription.channel_id, channel_id);

    // A podcaster's channel also has a banner, which must not replace the photo.
    response["header"]["musicVisualHeaderRenderer"]["thumbnail"] = json!({"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[
        {"url":"https://yt3.googleusercontent.com/banner=w540-h225","width":540,"height":225}
    ]}}});
    let header = parse_page(&response, "").unwrap().header.unwrap();
    assert_eq!(
        header.thumbnail.as_deref(),
        Some("https://yt3.googleusercontent.com/photo=w226")
    );
    assert_eq!(
        header.banner.as_deref(),
        Some("https://yt3.googleusercontent.com/banner=w540-h225")
    );
}

#[test]
fn artist_subscription_rejects_invalid_channels_and_missing_state() {
    for button in [
        json!({"channelId":"UCshort","subscribed":false}),
        json!({"channelId":"UCUDVBtnOQi4c7E8jebpjc9/","subscribed":false}),
        json!({"channelId":"UCUDVBtnOQi4c7E8jebpjc9Q"}),
        json!({"channelId":"UCUDVBtnOQi4c7E8jebpjc9Q","subscribed":"false"}),
    ] {
        let response = json!({"header":{"musicImmersiveHeaderRenderer":{
            "subscriptionButton":{"subscribeButtonRenderer":button}
        }}});
        assert!(ArtistSubscription::from_response(&response).is_err());
    }
}

#[test]
fn expanded_artist_biography_keeps_the_services_attribution_links() -> Result<()> {
    let value = serde_json::from_str(include_str!(
        "../../fixtures/artists/daft-punk-attribution.json"
    ))?;
    let page = parse_page(&value, "Artist")?;
    let header = page.header.context("missing artist header")?;
    let links: Vec<_> = header
        .description_links
        .iter()
        .map(|(range, url)| (page.description.get(range.clone()), url.as_str()))
        .collect();
    assert_eq!(
        links,
        [
            (
                Some("https://en.wikipedia.org/wiki/Daft_Punk"),
                "https://en.wikipedia.org/wiki/Daft_Punk"
            ),
            (
                Some("http://creativecommons.org/licenses/b..."),
                "http://creativecommons.org/licenses/by-sa/3.0/legalcode"
            ),
        ]
    );
    let mut response = value;
    response["header"]["musicImmersiveHeaderRenderer"]["description"]["runs"][1]["navigationEndpoint"]
        ["urlEndpoint"]["url"] = json!("https://name:password@example.com");
    let header = parse_page(&response, "Artist")?
        .header
        .context("missing artist header")?;
    assert_eq!(header.description_links.len(), 1);
    assert_eq!(
        header.description_links[0].1.as_str(),
        "http://creativecommons.org/licenses/by-sa/3.0/legalcode"
    );
    Ok(())
}

#[test]
fn artist_page_parses_about_views_from_description_shelf() -> Result<()> {
    let response = json!({
        "header": {
            "musicImmersiveHeaderRenderer": {
                "title": {"runs": [{"text": "Dua Lipa"}]},
                "description": {"runs": [{"text": "English singer."}]}
            }
        },
        "contents": {
            "singleColumnBrowseResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [{
                                    "musicDescriptionShelfRenderer": {
                                        "header": {"runs": [{"text": "About"}]},
                                        "subheader": {"runs": [{"text": "16,978,076,061 views"}]},
                                        "description": {"runs": [{"text": "English singer."}]}
                                    }
                                }]
                            }
                        }
                    }
                }]
            }
        }
    });
    let page = parse_page(&response, "Artist")?;
    let header = page.header.context("missing artist header")?;
    assert_eq!(header.about_views, "16,978,076,061 views");
    Ok(())
}

#[test]
fn a_finished_section_list_does_not_use_a_nested_shelf_continuation() {
    let mut response = continued_page(json!("visitor"), "page-token");
    response["continuationContents"]["sectionListContinuation"]
        .as_object_mut()
        .unwrap()
        .remove("continuations");
    assert!(
        parse_page(&response, "More")
            .unwrap()
            .continuation
            .is_none()
    );
    let shelf = json!({"continuationContents":{"musicShelfContinuation":{
        "contents":[],"continuations":[{"nextContinuationData":{"continuation":"library-token"}}]
    }}});
    assert_eq!(
        parse_page(&shelf, "Library")
            .unwrap()
            .continuation
            .as_ref()
            .map(Continuation::token),
        Some("library-token")
    );
}

#[test]
fn library_chips_and_sort_follow_the_service_and_stay_with_the_account() {
    let session = synthetic_session("0", "user||");
    let catalog = Catalog::with_session(Some(session)).unwrap();
    let categories = [
        ("Playlists", "FEmusic_liked_playlists"),
        ("Songs", "FEmusic_liked_videos"),
    ];
    let response = library_page(&categories, None);
    let page = bind_first_page(&catalog, &response, "Library").unwrap();
    assert_eq!(page.shelves[0].items[0].id(), "VLLM");
    let filters = page.library.unwrap();
    assert!(filters.clear.is_none());
    let chips: Vec<_> = filters
        .chips
        .iter()
        .map(|chip| (chip.label.as_str(), chip.selected, chip.target.id.as_str()))
        .collect();
    assert_eq!(
        chips,
        [
            ("Playlists", false, "FEmusic_liked_playlists"),
            ("Songs", false, "FEmusic_liked_videos")
        ]
    );
    let sort: Vec<_> = filters
        .sort
        .iter()
        .map(|choice| {
            (
                choice.label.as_str(),
                choice.selected,
                choice.reload.as_ref().unwrap().token(),
            )
        })
        .collect();
    assert_eq!(
        sort,
        [
            ("Recent activity", false, "activity-token"),
            ("Recently saved", true, "saved-token")
        ]
    );
    // A sorted reload is a continuation of this account's page, never a guest's.
    let reload = filters.sort[0].reload.as_ref();
    assert!(catalog.page_request("browse", json!({}), reload).is_ok());
    assert!(
        Catalog::new()
            .unwrap()
            .page_request("browse", json!({}), reload)
            .is_err()
    );

    let filters = parse_page(&library_page(&categories, Some("Songs")), "Songs")
        .unwrap()
        .library
        .unwrap();
    assert_eq!(filters.clear.unwrap().id, "FEmusic_library_landing");
    assert_eq!(filters.chips.len(), 1);
    assert!(filters.chips[0].selected);
    assert_eq!(filters.chips[0].target.id, "FEmusic_library_landing");
    assert!(
        parse_page(&continued_page(json!("visitor"), "token"), "More")
            .unwrap()
            .library
            .is_none()
    );
}

#[test]
fn discography_reload_chips_parse_and_bind_visitor() {
    let chip = |label, selected, nav, deselect| {
        json!({
            "chipCloudChipRenderer": {
                "text": {"runs": [{"text": label}]},
                "isSelected": selected,
                "navigationEndpoint": {
                    "browseSectionListReloadEndpoint": {
                        "continuation": {"reloadContinuationData": {"continuation": nav}}
                    }
                },
                "onDeselectedCommand": {
                    "browseSectionListReloadEndpoint": {
                        "continuation": {"reloadContinuationData": {"continuation": deselect}}
                    }
                }
            }
        })
    };
    let response = json!({
        "responseContext": {"visitorData": "discog-visitor"},
        "contents": {
            "singleColumnBrowseResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "header": {
                                    "musicSideAlignedItemRenderer": {
                                        "startItems": [{
                                            "chipCloudRenderer": {
                                                "chips": [
                                                    chip("Albums", true, "albums-token", "all-token"),
                                                    chip("Singles & EPs", false, "singles-token", "all-token"),
                                                ]
                                            }
                                        }]
                                    }
                                },
                                "contents": []
                            }
                        }
                    }
                }]
            }
        }
    });
    let catalog = Catalog::new().unwrap();
    let filters = bind_first_page(&catalog, &response, "Daft Punk")
        .unwrap()
        .library
        .unwrap();
    assert!(filters.chips.is_empty());
    assert_eq!(filters.reload_chips.len(), 2);
    assert_eq!(filters.reload_chips[0].label, "Albums");
    assert!(filters.reload_chips[0].selected);
    assert_eq!(
        filters.reload_chips[0].reload.as_ref().unwrap().token(),
        "all-token"
    );
    assert_eq!(filters.reload_chips[1].label, "Singles & EPs");
    assert!(!filters.reload_chips[1].selected);
    assert_eq!(
        filters.reload_chips[1].reload.as_ref().unwrap().token(),
        "singles-token"
    );
    assert!(
        catalog
            .page_request("browse", json!({}), filters.reload_chips[1].reload.as_ref())
            .is_ok()
    );
}

#[test]
fn shelf_more_pages_take_the_shelf_title_from_their_header() {
    let page = parse_page(
        &json!({
            "header":{"musicHeaderRenderer":{"title":{"runs":[{"text":"Coffee shop blends"}]}}},
            "contents":[{"gridRenderer":{"items":[{"musicTwoRowItemRenderer":{
                "title":{"runs":[{"text":"A playlist"}]},
                "navigationEndpoint":{"browseEndpoint":{"browseId":"VLplaylist"}}
            }}]}}]
        }),
        "More",
    )
    .unwrap();
    assert_eq!(page.title, "Coffee shop blends");
    assert!(
        page.header.is_none(),
        "A titled grid is not an album-style page"
    );
}

#[test]
fn owned_playlist_metadata_comes_from_its_editable_header() {
    let mut response = json!({"contents":{"twoColumnBrowseResultsRenderer":{
        "tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[{
            "musicEditablePlaylistDetailHeaderRenderer":{
                "playlistId":"owned-playlist",
                "header":{"musicResponsiveHeaderRenderer":{
                    "title":{"runs":[{"text":"My playlist"}]},
                    "description":{"musicDescriptionShelfRenderer":{"description":{"runs":[{"text":"Display description"}]}}}
                }},
                "editHeader":{"musicPlaylistEditHeaderRenderer":{
                    "title":{"runs":[{"text":"My playlist"}]},
                    "description":{"runs":[{"text":"Full editable description"}]},
                    "privacy":"UNLISTED"
                }}
            }
        }]}}}}],
        "secondaryContents":{"sectionListRenderer":{"contents":[]}}
    }}});
    let page = parse_page(&response, "Playlist").unwrap();
    assert!(page.editable);
    assert_eq!(page.title, "My playlist");
    assert_eq!(page.description, "Full editable description");
    assert_eq!(page.privacy.as_deref(), Some("UNLISTED"));

    let section = &mut response["contents"]["twoColumnBrowseResultsRenderer"]["tabs"][0]["tabRenderer"]
        ["content"]["sectionListRenderer"]["contents"][0];
    *section = json!({"musicResponsiveHeaderRenderer":{
        "title":{"runs":[{"text":"Someone else's playlist"}]},
        "description":{"musicDescriptionShelfRenderer":{"description":{"runs":[{"text":"Public description"}]}}},
        "menu":{"editablePlaylistId":"an-unrelated-playlist"}
    }});
    let page = parse_page(&response, "Playlist").unwrap();
    assert!(!page.editable);
    assert_eq!(page.description, "Public description");
    assert_eq!(page.privacy, None);
}

#[test]
fn related_page_keeps_about_the_artist_description_section() {
    let response = json!({
        "contents": {
            "sectionListRenderer": {
                "contents": [
                    {
                        "musicDescriptionShelfRenderer": {
                            "header": {"runs": [{"text": "About the artist"}]},
                            "subheader": {"runs": [{"text": "80M monthly audience"}]},
                            "description": {"runs": [
                                {"text": "Biography text ("},
                                {
                                    "text": "https://example.com/bio",
                                    "navigationEndpoint": {
                                        "urlEndpoint": {"url": "https://example.com/bio"}
                                    }
                                },
                                {"text": ")"},
                            ]},
                            "footer": {"runs": [{"text": "Source: Wikipedia"}]}
                        }
                    }
                ]
            }
        }
    });
    let page = parse_page(&response, "Related").unwrap();
    assert_eq!(
        page.about,
        Some(DescriptionSection {
            title: "About the artist".into(),
            subheader: Some("80M monthly audience".into()),
            description: "Biography text (https://example.com/bio)".into(),
            links: vec![(16..39, "https://example.com/bio".parse().unwrap())],
            footer: Some("Source: Wikipedia".into()),
        })
    );
}

#[test]
fn landmarks_found_in_one_walk_match_separate_searches() {
    let response = json!({
        "contents": [
            {"deep": {"shelf": "nested in the first section"}},
            {"shelf": "held by the second section"},
        ],
        "header": {"shelf": "after the contents", "title": "header title"},
    });
    let [shelf, title, absent] =
        crate::catalog::json::find_each(&response, ["shelf", "title", "absent"]);
    assert_eq!(shelf, Some(&json!("nested in the first section")));
    assert_eq!(title, Some(&json!("header title")));
    assert_eq!(absent, None);
    assert_eq!(find(&response, "shelf"), shelf);
    // A key an object holds wins over one deeper in an earlier value.
    let shallow = json!({"a": {"key": "deep"}, "key": "shallow"});
    assert_eq!(find(&shallow, "key"), Some(&json!("shallow")));
}
