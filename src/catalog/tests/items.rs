use super::*;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{num::NonZeroUsize, sync::Arc};

#[test]
fn collection_play_uses_only_its_thumbnail_control_and_is_not_persisted() {
    let mut row = json!({"musicTwoRowItemRenderer":{
        "title":{"simpleText":"Playlist"},
        "navigationEndpoint":{"browseEndpoint":{"browseId":"VLplaylist"}},
        "thumbnailOverlay":{"musicItemThumbnailOverlayRenderer":{"content":{"musicPlayButtonRenderer":{
            "playNavigationEndpoint":{"watchPlaylistEndpoint":{"playlistId":"playlist", "params":"wAEB", "index":3}}
        }}}},
        "menu":{"watchPlaylistEndpoint":{"playlistId":"unrelated-menu-playlist"}}
    }});
    let Some(Item::Collection(collection)) = parse_item(&row) else {
        panic!("expected a collection")
    };
    let play = collection.details.play.as_ref().unwrap();
    assert_eq!(
        play.request(),
        json!({"playlistId":"playlist", "params":"wAEB", "index":3})
    );
    assert!(!format!("{play:?}").contains("wAEB"));
    let restored: Collection =
        serde_json::from_value(serde_json::to_value(collection).unwrap()).unwrap();
    assert!(restored.details.play.is_none());
    row["musicTwoRowItemRenderer"]["thumbnailOverlay"] = Value::Null;
    let Some(Item::Collection(collection)) = parse_item(&row) else {
        panic!("expected a collection")
    };
    assert!(collection.details.play.is_none());
}

#[test]
fn playlist_targets_require_an_unambiguous_valid_issued_playlist() {
    for navigation in [
        json!({"watchPlaylistEndpoint":{}}),
        json!({"watchPlaylistEndpoint":{"playlistId":""}}),
        json!({"watchPlaylistEndpoint":{"playlistId":"../other"}}),
        json!({"watchPlaylistEndpoint":{"playlistId":"valid", "params":"bad%XX"}}),
        json!({"watchPlaylistEndpoint":{"playlistId":"valid", "index":-1}}),
        json!({"watchEndpoint":{"videoId":"invalid", "playlistId":"valid"}}),
        json!({"watchEndpoint":{"videoId":"abcdefghijk"}}),
        json!({"watchEndpoint":{"videoId":"abcdefghijk", "playlistId":"valid"}, "watchPlaylistEndpoint":{"playlistId":"another"}}),
    ] {
        assert!(PlaylistTarget::from_navigation(&navigation).is_none());
    }
}

#[test]
fn video_cards_keep_their_view_counts() {
    // An artist page's Videos card as the service returned it on 2026-11-21.
    let card = json!({"musicTwoRowItemRenderer":{
        "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_RECTANGLE_16_9",
        "title":{"runs":[{"text":"Everywhere"}]},
        "subtitle":{"runs":[
            {"text":"Fleetwood Mac","navigationEndpoint":{"browseEndpoint":{"browseId":"UCCzULu3prrEaPvM2ZtkJlYQ"}}},
            {"text":" • "},
            {"text":"144M views"}
        ]},
        "navigationEndpoint":{"watchEndpoint":{"videoId":"YF1R0hc5Q2I"}}
    }});
    let item = parse_item(&card).unwrap();
    assert_eq!(item.card_subtitle(), "Fleetwood Mac • 144M views");
    let Item::Track(track) = item else {
        panic!("A video card plays as a track")
    };
    assert_eq!(track.artist, "Fleetwood Mac");
}

#[test]
fn shelf_layouts_keep_responsive_songs_and_wide_video_carousels() {
    let cards = json!({"musicTwoRowItemRenderer":{
        "title":{"simpleText":"Album"},
        "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}},
        "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_SQUARE"
    }});
    let videos = json!({"musicTwoRowItemRenderer":{
        "title":{"simpleText":"Video"},
        "navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}},
        "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_RECTANGLE_16_9"
    }});
    let songs = json!({"musicResponsiveListItemRenderer":{
        "title":{"simpleText":"Song"},
        "playlistItemData":{"videoId":"abcdefghijk"}
    }});
    for (item, layout) in [
        (cards, ShelfLayout::Cards),
        (videos, ShelfLayout::Videos),
        (songs.clone(), ShelfLayout::Songs),
        (episode_row(), ShelfLayout::Episodes),
    ] {
        let page = parse_page(
            &json!({"contents":[{"musicCarouselShelfRenderer":{
                "header":{"musicCarouselShelfBasicHeaderRenderer":{"title":{"simpleText":"Shelf"}}},
                "contents":[item]
            }}]}),
            "Home",
        )
        .unwrap();
        assert_eq!(page.shelves.len(), 1);
        assert_eq!(page.shelves[0].layout, layout);
        assert_eq!(page.shelves[0].items.len(), 1);
    }
    for (hint, layout) in [
        ("COLLECTION_STYLE_ITEM_SIZE_MEDIUM", ShelfLayout::Cards),
        ("COLLECTION_STYLE_ITEM_SIZE_SMALL", ShelfLayout::SmallCards),
    ] {
        let page = parse_page(
            &json!({"contents":[{"musicCarouselShelfRenderer":{
                "contents":[{"musicTwoRowItemRenderer":{
                    "title":{"simpleText":"Alternate album"},
                    "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalternate"}}
                }}],
                "itemSize":hint
            }}]}),
            "Album",
        )
        .unwrap();
        assert_eq!(page.shelves[0].layout, layout);
    }
    let list = parse_page(
        &json!({"contents":[{"musicShelfRenderer":{"contents":[songs]}}]}),
        "Songs",
    )
    .unwrap();
    assert_eq!(list.shelves[0].layout, ShelfLayout::Songs);
}

#[test]
fn mixed_listen_again_shelf_stays_square_and_parses_header_avatar_and_pins() {
    let playlist = json!({"musicTwoRowItemRenderer":{
        "title":{"simpleText":"Real"},
        "subtitle":{"runs":[{"text":"nymadeap"},{"text":" • "},{"text":"346 tracks"}]},
        "subtitleBadges":[{"musicInlineBadgeRenderer":{"icon":{"iconType":"KEEP"}}}],
        "navigationEndpoint":{"browseEndpoint":{"browseId":"VLPLreal"}},
        "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_SQUARE"
    }});
    let video = json!({"musicTwoRowItemRenderer":{
        "title":{"simpleText":"Music Video"},
        "subtitle":{"runs":[{"text":"Artist"}]},
        "navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}},
        "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_RECTANGLE_16_9"
    }});
    let page = parse_page(
        &json!({"contents":[{"musicCarouselShelfRenderer":{
            "header":{"musicCarouselShelfBasicHeaderRenderer":{
                "strapline":{"simpleText":"nymadeap"},
                "title":{"simpleText":"Listen again"},
                "thumbnail":{"musicThumbnailRenderer":{
                    "thumbnail":{"thumbnails":[{"url":"https://lh3.googleusercontent.com/a/avatar=s120","width":120,"height":120}]},
                    "thumbnailCrop":"MUSIC_THUMBNAIL_CROP_UNSPECIFIED"
                }}
            }},
            "contents":[playlist, video]
        }}]}),
        "Home",
    )
    .unwrap();
    assert_eq!(page.shelves.len(), 1);
    let shelf = &page.shelves[0];
    assert_eq!(
        shelf.layout,
        ShelfLayout::Cards,
        "a mixed Listen again shelf must stay square instead of stretching playlists to 16:9"
    );
    assert_eq!(
        shelf.thumbnail,
        Some(ShelfThumbnail {
            url: "https://lh3.googleusercontent.com/a/avatar=s120".into(),
            circle: true,
        })
    );
    let Item::Collection(collection) = &shelf.items[0] else {
        panic!("first item must be a collection");
    };
    assert!(collection.details.pinned);

    let album_header = parse_page(
        &json!({"contents":[{"musicCarouselShelfRenderer":{
            "header":{"musicCarouselShelfBasicHeaderRenderer":{
                "strapline":{"simpleText":"BECAUSE YOU LISTENED TO"},
                "title":{"runs":[{
                    "text":"Album",
                    "navigationEndpoint":{"browseEndpoint":{"browseId":"MPRElistened"}}
                }]},
                "thumbnail":{"musicThumbnailRenderer":{
                    "thumbnail":{"thumbnails":[{"url":"https://lh3.googleusercontent.com/album-cover=w120-h120","width":120,"height":120}]},
                    "thumbnailCrop":"MUSIC_THUMBNAIL_CROP_UNSPECIFIED"
                }}
            }},
            "contents":[{"musicTwoRowItemRenderer":{
                "title":{"simpleText":"Related"},
                "navigationEndpoint":{"browseEndpoint":{"browseId":"MPRErelated"}},
                "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_SQUARE"
            }}]
        }}]}),
        "Home",
    )
    .unwrap();
    assert_eq!(
        album_header.shelves[0].link,
        Some(BrowseLink::new("MPRElistened", "Album")),
        "the title opens the album it names"
    );
    assert_eq!(
        album_header.shelves[0].thumbnail,
        Some(ShelfThumbnail {
            url: "https://lh3.googleusercontent.com/album-cover=w120-h120".into(),
            circle: false,
        })
    );
}

#[test]
fn carousel_keeps_the_service_column_height() {
    let page = parse_page(
        &json!({"contents":[{"musicCarouselShelfRenderer":{
            "numItemsPerColumn":"5",
            "contents":[{"musicResponsiveListItemRenderer":{
                "title":{"simpleText":"Song"},
                "playlistItemData":{"videoId":"abcdefghijk"}
            }}]
        }}]}),
        "Bollywood & Indian",
    )
    .unwrap();
    assert_eq!(
        page.shelves[0].rows_per_column.map(NonZeroUsize::get),
        Some(5)
    );
}

#[test]
fn home_shelves_keep_their_straplines() {
    // Headers as the Energize filter returned them on 2026-11-21.
    let shelf = |header: Value| {
        json!({"musicCarouselShelfRenderer":{
            "header":{"musicCarouselShelfBasicHeaderRenderer":header},
            "contents":[{"musicTwoRowItemRenderer":{"title":{"simpleText":"Mix"},"navigationEndpoint":{"browseEndpoint":{"browseId":"VLRDmix"}}}}]
        }})
    };
    let response = json!({"contents":[
        shelf(json!({"title":{"runs":[{"text":"Motivation"}]},"strapline":{"runs":[{"text":"Boosting your energy"}]}})),
        shelf(json!({"title":{"runs":[{"text":"Pop bangers"}]}})),
    ]});
    let page = parse_page(&response, "Home").unwrap();
    assert_eq!(page.shelves[0].strapline, "BOOSTING YOUR ENERGY");
    assert_eq!(page.shelves[0].title, "Motivation");
    assert!(page.shelves[1].strapline.is_empty());
}

#[test]
fn only_a_guest_is_invited_to_name_favorite_artists() {
    let page = |endpoint: Value| {
        let response = json!({"contents":[
            {"musicCarouselShelfRenderer":{"contents":[{"musicTwoRowItemRenderer":{"title":{"simpleText":"Mix"},"navigationEndpoint":{"browseEndpoint":{"browseId":"VLRDmix"}}}}]}},
            {"musicTastebuilderShelfRenderer":{
                "thumbnail":{"musicTastebuilderShelfThumbnailRenderer":{"thumbnail":{"thumbnails":[{"url":"https://www.youtube.com/img/music/tastebuilder/US_372_X_114.png","width":372,"height":114},{"url":"https://www.youtube.com/img/music/tastebuilder/US_992_X_304.png","width":992,"height":304}]}}},
                "primaryText":{"runs":[{"text":"Tell us which artists you like"}]},
                "secondaryText":{"runs":[{"text":"We'll create an experience just for you"}]},
                "actionButton":{"buttonRenderer":{"text":{"runs":[{"text":"Let's go"}]},"navigationEndpoint":endpoint}}
            }}
        ]});
        parse_page(&response, "Home").unwrap()
    };
    let guest = page(
        json!({"modalEndpoint":{"modal":{"modalWithTitleAndButtonRenderer":{"button":{"buttonRenderer":{"navigationEndpoint":{"signInEndpoint":{"hack":true}}}}}}}}),
    );
    let invitation = &guest.shelves[1];
    assert_eq!(invitation.layout, ShelfLayout::TasteBuilder);
    assert_eq!(invitation.title, "Tell us which artists you like");
    assert_eq!(
        invitation.thumbnail.as_ref().unwrap().url,
        "https://www.youtube.com/img/music/tastebuilder/US_992_X_304.png"
    );
    assert_eq!(
        invitation.strapline,
        "We'll create an experience just for you"
    );
    let account = page(json!({"browseEndpoint":{"browseId":"FEmusic_tastebuilder"}}));
    assert_eq!(account.shelves.len(), 1);
}

#[test]
fn shelf_more_controls_preserve_scoped_labels_and_parameterized_destinations() {
    let mut response = json!({"contents":[
        {"musicShelfRenderer":{
            "title":{"simpleText":"Top songs"},
            "bottomText":{"simpleText":"Show all"},
            "bottomEndpoint":{"browseEndpoint":{"browseId":"VLOLAKartist", "params":"ggMCCAI%3D"}},
            "contents":[{"musicResponsiveListItemRenderer":{"title":{"simpleText":"Song"},"playlistItemData":{"videoId":"abcdefghijk"}}}]
        }},
        {"musicCarouselShelfRenderer":{
            "header":{"musicCarouselShelfBasicHeaderRenderer":{
                "title":{"runs":[{"text":"Albums", "navigationEndpoint":{"browseEndpoint":{"browseId":"MPADartist", "params":"title-only"}}}]},
                "moreContentButton":{"buttonRenderer":{"text":{"simpleText":"More"},"navigationEndpoint":{"browseEndpoint":{"browseId":"MPADartist", "params":"ggMIegYIARoCAQI%3D"}}}}
            }},
            "contents":[{"musicTwoRowItemRenderer":{"title":{"simpleText":"Album"}, "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}}}]
        }}
    ]});
    let page = parse_page(&response, "Artist").unwrap();
    let Some(ShelfMore::Browse(songs)) = &page.shelves[0].more else {
        panic!("Top songs must open Show all");
    };
    assert_eq!(songs.title, "Show all");
    assert_eq!(songs.id, "VLOLAKartist");
    assert_eq!(songs.params.as_deref(), Some("ggMCCAI%3D"));
    let Some(ShelfMore::Browse(albums)) = &page.shelves[1].more else {
        panic!("Albums must open More");
    };
    assert_eq!(albums.title, "More");
    assert_eq!(albums.id, "MPADartist");
    assert_eq!(albums.params.as_deref(), Some("ggMIegYIARoCAQI%3D"));

    response["contents"][0]["musicShelfRenderer"]["bottomEndpoint"]["browseEndpoint"]["params"] =
        json!("bad%XX");
    response["contents"][1]["musicCarouselShelfRenderer"]["header"]["musicCarouselShelfBasicHeaderRenderer"]
        ["moreContentButton"] = Value::Null;
    let page = parse_page(&response, "Artist").unwrap();
    assert!(page.shelves[0].more.is_none());
    assert!(
        page.shelves[1].more.is_none(),
        "A title link must not fabricate a More control"
    );
    response["contents"][0]["musicShelfRenderer"]["bottomEndpoint"]["browseEndpoint"]["params"] =
        json!("valid");
    response["contents"][0]["musicShelfRenderer"]["bottomText"] = json!({"simpleText":""});
    assert!(
        parse_page(&response, "Artist").unwrap().shelves[0]
            .more
            .is_none()
    );
}

#[test]
fn song_mixes_play_all_starts_the_issued_queue_from_its_first_song() {
    let mut response = json!({"contents":[{"musicCarouselShelfRenderer":{
        "header":{"musicCarouselShelfBasicHeaderRenderer":{
            "title":{"runs":[{"text":"Song mixes"}]},
            "moreContentButton":{"buttonRenderer":{"text":{"runs":[{"text":"Play all"}]},
                "navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk","params":"KgtzaGVsZg%3D%3D"}}}}
        }},
        "contents":[{"musicResponsiveListItemRenderer":{"title":{"simpleText":"Song"},"playlistItemData":{"videoId":"abcdefghijk"}}}]
    }}]});
    let page = parse_page(&response, "Home").unwrap();
    let Some(ShelfMore::Play { title, watch }) = &page.shelves[0].more else {
        panic!("Song mixes must offer Play all");
    };
    assert_eq!(title, "Play all");
    assert_eq!(
        watch.request("abcdefghijk").unwrap()["params"],
        "KgtzaGVsZg%3D%3D",
        "Play all must keep the service's queue of the shelf's songs"
    );

    response["contents"][0]["musicCarouselShelfRenderer"]["header"]["musicCarouselShelfBasicHeaderRenderer"]
        ["moreContentButton"]["buttonRenderer"]["navigationEndpoint"]["watchEndpoint"]["videoId"] =
        json!("zyxwvutsrqp");
    assert!(
        parse_page(&response, "Home").unwrap().shelves[0]
            .more
            .is_none(),
        "Play all must not start from a song the shelf doesn't show"
    );
}

#[test]
fn collections_keep_the_links_in_their_visible_subtitles() -> Result<()> {
    let rows: Vec<Value> = serde_json::from_str(include_str!(
        "../../fixtures/collections/linked-subtitles.json"
    ))?;
    assert_eq!(rows.len(), 4);
    for (row, (label, artist, id)) in rows.iter().zip([
        (
            "Single • Diane Butler",
            "Diane Butler",
            "UCAp2cMJvNFn6Bw9vzyB-2pg",
        ),
        (
            "Album • Daft Punk • 2013",
            "Daft Punk",
            "UCRr1xG_2WIDs18a6cIiCxeA",
        ),
        (
            "Playlist • The Vinci Town • 104 views",
            "The Vinci Town",
            "UCQ8VT9iC4nEJKnDq_qSK5QQ",
        ),
        (
            "Listen and Laugh",
            "Listen and Laugh",
            "UCE0T7l3JAU6E5NnZlCSHQXg",
        ),
    ]) {
        let Some(Item::Collection(collection)) = parse_item(row) else {
            bail!("missing collection");
        };
        assert_eq!(collection.subtitle, label);
        let runs = &collection.details.subtitle_runs;
        assert_eq!(runs.iter().map(CreditRun::label).collect::<String>(), label);
        assert_eq!(
            runs.iter()
                .filter_map(CreditRun::link)
                .map(|link| (link.title.as_str(), link.id.as_str()))
                .collect::<Vec<_>>(),
            [(artist, id)],
        );
    }
    Ok(())
}

#[test]
fn playlist_card_keeps_its_cover_and_linked_creator_avatar() {
    let Item::Collection(card) = parse_item(&json!({"musicTwoRowItemRenderer":{
        "title":{"simpleText":"Community playlist"},
        "navigationEndpoint":{"browseEndpoint":{"browseId":"VLPLplaylist"}},
        "thumbnailRenderer":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[
            {"url":"https://example.com/cover","width":360}
        ]}}},
        "thumbnailCornerOverlay":{"musicThumbnailRenderer":{
            "thumbnail":{"thumbnails":[{"url":"https://example.com/avatar","width":96}]},
            "accessibilityData":{"accessibilityData":{"label":"Playlist creator"}},
            "onTap":{"browseEndpoint":{"browseId":"UCcreator","params":"issued%3D"}}
        }}
    }}))
    .unwrap() else {
        panic!("Expected a playlist card");
    };
    assert_eq!(card.thumbnail.as_deref(), Some("https://example.com/cover"));
    let (url, owner) = card.details.thumbnail_corner.as_deref().unwrap();
    assert_eq!(url, "https://example.com/avatar");
    assert_eq!(owner.title, "Playlist creator");
    assert_eq!(owner.id, "UCcreator");
    assert_eq!(owner.params.as_deref(), Some("issued%3D"));
}

#[test]
fn creator_columns_keep_collaborators_and_separate_play_counts() {
    let row = json!({"musicResponsiveListItemRenderer":{
        "flexColumns":[
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"A song","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}}}]}}},
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[
                {"text":"Artist A","navigationEndpoint":{"browseEndpoint":{"browseId":"UCfirst"}}},
                {"text":" & "},
                {"text":"Artist B","navigationEndpoint":{"browseEndpoint":{"browseId":"UCsecond"}}}
            ]}}},
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"1.2B plays"}]}}},
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"The album","navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}}]}}}
        ]
    }});
    let track = parsed_track(&row);
    assert_eq!(track.artist, "Artist A & Artist B");
    assert_eq!(track.details.plays.as_deref(), Some("1.2B plays"));
    assert_eq!(track.album.as_deref(), Some("The album"));
    assert_eq!(track.details.artist_id.as_deref(), Some("UCfirst"));
    let restored: Track = serde_json::from_value(serde_json::to_value(&track).unwrap()).unwrap();
    assert!(restored.details.plays.is_none());
    assert_eq!(restored.artist, track.artist);

    let mixed = json!({"musicResponsiveListItemRenderer":{
        "title":{"runs":[{"text":"A song","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}}}]},
        "subtitle":{"runs":[
            {"text":"Song • "},
            {"text":"Artist A","navigationEndpoint":{"browseEndpoint":{"browseId":"UCfirst"}}},
            {"text":" & "},
            {"text":"Artist B","navigationEndpoint":{"browseEndpoint":{"browseId":"UCsecond"}}},
            {"text":" • "},
            {"text":"The album","navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}},
            {"text":" • 1.2B plays"}
        ]}
    }});
    let track = parsed_track(&mixed);
    assert_eq!(track.artist, "Artist A & Artist B");
    assert!(
        track.details.plays.is_none(),
        "A mixed subtitle is not a dedicated play-count column"
    );
}

#[test]
fn playlist_rows_keep_the_shape_of_their_cover() {
    let wide = |width, height| {
        let row = json!({"musicResponsiveListItemRenderer":{
            "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[
                {"url":"https://i.ytimg.com/pl_c/PLcover/studio.jpg","width":width,"height":height}
            ]}}},
            "navigationEndpoint":{"browseEndpoint":{"browseId":"VLPLcover"}},
            "flexColumns":[
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"A playlist"}]}}}
            ]
        }});
        let Some(Item::Collection(playlist)) = parse_item(&row) else {
            panic!("a playlist row");
        };
        playlist.details.wide_thumbnail
    };
    assert!(wide(1280, 720));
    assert!(!wide(576, 576));
}

#[test]
fn rows_keep_the_services_byline_explicit_badge_and_frame_shape() {
    let row = json!({"musicResponsiveListItemRenderer":{
        "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[
            {"url":"https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg","width":400,"height":225}
        ]}}},
        "badges":[{"musicInlineBadgeRenderer":{"icon":{"iconType":"MUSIC_EXPLICIT_BADGE"}}}],
        "flexColumns":[
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"A song","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}}}]}}},
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[
                {"text":"Song"},{"text":" • "},
                {"text":"Artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}
            ]}}},
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"28M plays"}]}}},
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{}}}
        ]
    }});
    let track = parsed_track(&row);
    assert_eq!(
        track.details.byline.as_deref(),
        Some("Song • Artist • 28M plays")
    );
    assert!(track.details.explicit);
    assert!(track.details.wide_thumbnail);
    let restored: Track = serde_json::from_value(serde_json::to_value(&track).unwrap()).unwrap();
    assert!(restored.details.byline.is_none());
    assert!(
        restored.details.explicit,
        "a saved queue keeps the explicit badge"
    );

    let mut mood = navigation("Chill", "ggMPOg1uX1JOQWZFeDByc2Jm");
    mood["musicNavigationButtonRenderer"]["solid"] = json!({"leftStripeColor": 4288988671u64});
    let Some(Item::Navigation(link)) = parse_item(&mood) else {
        panic!("expected a mood link");
    };
    assert_eq!(link.accent, Some(0xa4c5ff));
}

#[test]
fn top_result_cards_keep_their_own_play_shuffle_and_mix() {
    let button = |icon: &str, playlist: &str| {
        json!({"buttonRenderer":{
            "icon":{"iconType":icon},
            "command":{"watchPlaylistEndpoint":{"playlistId":playlist}}
        }})
    };
    let card = json!({"musicCardShelfRenderer":{
        "title":{"runs":[{"text":"An artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}]},
        "buttons":[
            button("MUSIC_SHUFFLE", "RDAOshuffle"),
            button("MIX", "RDEMmix")
        ]
    }});
    let Some(Item::Collection(artist)) = parse_item(&card) else {
        panic!("expected an artist");
    };
    let playlist = |target: &Option<Arc<PlaylistTarget>>| {
        target
            .as_ref()
            .and_then(|target| target.0.playlist_id.clone())
    };
    assert_eq!(
        playlist(&artist.details.shuffle).as_deref(),
        Some("RDAOshuffle")
    );
    assert_eq!(playlist(&artist.details.mix).as_deref(), Some("RDEMmix"));
    assert!(artist.details.play.is_none());

    let card = json!({"musicCardShelfRenderer":{
        "title":{"runs":[{"text":"An album","navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}}]},
        "buttons":[button("PLAY_ARROW", "OLAKalbum")]
    }});
    let Some(Item::Collection(album)) = parse_item(&card) else {
        panic!("expected an album");
    };
    assert_eq!(playlist(&album.details.play).as_deref(), Some("OLAKalbum"));
}

#[test]
fn top_results_show_the_buttons_and_heading_the_service_gives_each_kind() {
    // Captured from signed-out searches for "lofi", "ado うっせぇわ" and
    // "random access memories".
    let cards: Value =
        serde_json::from_str(include_str!("../../fixtures/search/top_results.json")).unwrap();
    let top = |kind: &str| {
        let page = parse_page(&json!({"contents":[cards[kind]]}), "Search").unwrap();
        page.shelves.into_iter().next().unwrap()
    };
    let controls = |shelf: &Shelf| match &shelf.items[0] {
        Item::Collection(collection) => collection.details.card.clone(),
        _ => panic!("expected a collection"),
    };
    // A radio offers only Play, then its menu rather than a page chevron.
    let radio = top("radio");
    assert_eq!(
        controls(&radio),
        CardControls {
            actions: vec![CardAction::Play],
            chevron: false
        }
    );
    let album = top("album");
    assert_eq!(
        controls(&album),
        CardControls {
            actions: vec![CardAction::Play, CardAction::Shuffle],
            chevron: true
        }
    );
    // A video's related items sit under the service's heading.
    let video = top("video");
    assert_eq!(video.title, "More from YouTube");
    assert!(matches!(&video.items[0], Item::Track(track) if track.details.wide_thumbnail));
    assert_eq!(video.items.len(), 2);
}

#[test]
fn featured_search_result_keeps_its_own_item_before_associated_tracks() {
    let page = parse_page(&json!({"contents":[
        {"musicCardShelfRenderer":{
            "title":{"runs":[{"text":"The artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}]},
            "subtitle":{"simpleText":"Artist • 67M monthly audience"},
            "contents":[
                {"musicResponsiveListItemRenderer":{"title":{"simpleText":"First song"},"playlistItemData":{"videoId":"abcdefghijk"}}},
                {"musicResponsiveListItemRenderer":{"title":{"simpleText":"Second song"},"playlistItemData":{"videoId":"lmnopqrstuv"}}}
            ]
        }},
        {"itemSectionRenderer":{"contents":[
            {"musicResponsiveListItemRenderer":{"title":{"runs":[{"text":"Another artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCanother"}}}]}}}
        ]}}
    ]}), "Search").unwrap();
    assert_eq!(page.shelves[0].layout, ShelfLayout::Featured);
    assert_eq!(
        page.shelves[0]
            .items
            .iter()
            .map(Item::title)
            .collect::<Vec<_>>(),
        ["The artist", "First song", "Second song"]
    );
    assert_eq!(
        page.shelves[0].items[0].subtitle(),
        "Artist • 67M monthly audience"
    );
    assert_eq!(page.shelves[1].items[0].title(), "Another artist");
    assert!(
        page.shelves[1].title.is_empty(),
        "Untitled service sections must not invent headings"
    );
}

#[test]
fn parses_durations_without_accepting_metadata() {
    assert_eq!(duration("4:27"), Some(267));
    assert_eq!(duration("1:02:03"), Some(3723));
    assert_eq!(duration("17M views"), None);
    assert_eq!(duration("2:75"), None);
}

#[test]
fn names_show_several_spaces_in_a_row_as_one() {
    let row = json!({"musicResponsiveListItemRenderer": {
        "playlistItemData":{"videoId":"abcdefghijk"},
        "flexColumns":[
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"A song   (Live)"}]}}},
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"An  artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}]}}}
        ]
    }});
    let track = parsed_track(&row);
    assert_eq!(track.title, "A song (Live)");
    assert_eq!(track.artist, "An artist");
    assert_eq!(track.artist_runs()[0].label(), "An artist");
}

#[test]
fn song_requires_a_real_video_id_and_title() {
    let row = json!({"musicResponsiveListItemRenderer": {
        "playlistItemData":{"videoId":"abcdefghijk"},
        "flexColumns":[
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"A song"}]}}},
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"An artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}},{"text":" • "},{"text":"3:42"}]}}}
        ]
    }});
    let track = parsed_track(&row);
    assert_eq!(track.artist, "An artist");
    assert_eq!(track.duration, Some(222));
    let mut invalid = row.clone();
    invalid["musicResponsiveListItemRenderer"]["playlistItemData"]["videoId"] =
        json!("invalid-video-id");
    assert!(parse_item(&invalid).is_none());
    assert!(parse_item(&json!({})).is_none());
}

#[test]
fn an_artist_without_a_channel_is_named_without_the_rest_of_the_byline() {
    let column = |label: &str| json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":label}]}}});
    for (columns, artist) in [
        (
            vec![
                "Various Artists • Christmas Party Karaoke • 2:02",
                "62K plays",
            ],
            "Various Artists",
        ),
        (
            vec!["Song • Unlinked Artist • 3:42", "1M plays"],
            "Unlinked Artist",
        ),
        (vec!["Songs: Ohia", "Magnolia Electric Co."], "Songs: Ohia"),
        (vec!["Video Age"], "Video Age"),
        (vec!["Song • 3:48"], "YouTube Music"),
    ] {
        let row = json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":"abcdefghijk"},
            "flexColumns": std::iter::once("A song").chain(columns).map(column).collect::<Vec<_>>()
        }});
        assert_eq!(parsed_track(&row).artist, artist);
    }
}

#[test]
fn renaming_a_linked_album_changes_neither_duration_nor_release_year() {
    let column = |runs: Vec<Value>| json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":runs}}});
    for (label, seconds) in [
        ("3:27", Some(207)),
        ("1:02:03", Some(3723)),
        ("2M views", None),
    ] {
        for source in ["byline", "fixed", "length"] {
            let parse = |album: &str| {
                let album = json!({"text":album,"navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}});
                let artist = json!({"text":"JAY-Z","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}});
                let mut columns = vec![column(vec![json!({"text":"Caught Their Eyes"})])];
                let mut row = json!({"playlistItemData":{"videoId":"abcdefghijk"}});
                if source == "byline" {
                    columns.push(column(vec![
                        artist,
                        json!({"text":" • "}),
                        album,
                        json!({"text":" • "}),
                        json!({"text":label}),
                    ]));
                } else {
                    columns.extend([column(vec![artist]), column(vec![album])]);
                    if source == "fixed" {
                        row["fixedColumns"] = json!([{"musicResponsiveListItemFixedColumnRenderer":{"text":{"simpleText":label}}}]);
                    } else {
                        row["lengthText"] = json!({"simpleText":label});
                    }
                }
                row["flexColumns"] = json!(columns);
                parsed_track(&json!({"musicResponsiveListItemRenderer":row}))
            };
            let baseline = parse("An album");
            assert_eq!(baseline.duration, seconds);
            assert_eq!(baseline.details.year, None);
            for title in ["4:44", "1999", "1:02:03"] {
                let renamed = parse(title);
                assert_eq!(renamed.album.as_deref(), Some(title));
                assert_eq!(
                    (renamed.duration, &renamed.details.year),
                    (baseline.duration, &baseline.details.year)
                );
            }
        }
    }
}

#[test]
fn issued_watch_targets_reject_malformed_and_conflicting_clicks() {
    let endpoint = json!({
        "videoId":"abcdefghijk", "playlistId":"OLAKplaylist", "params":"issued%3D", "index":2,
        "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":"MUSIC_VIDEO_TYPE_ATV"}}
    });
    let row = json!({"musicResponsiveListItemRenderer":{
        "title":{"runs":[{"text":"Song","navigationEndpoint":{"watchEndpoint":endpoint}}]},
        "playlistItemData":{"videoId":"abcdefghijk"},
        "menu":{"menuRenderer":{"items":[{"menuNavigationItemRenderer":{"navigationEndpoint":{
            "watchEndpoint":{"videoId":"lmnopqrstuv", "playlistId":"RDAMVMlmnopqrstuv", "params":"wAEB"}
        }}}]}}
    }});
    let valid = parsed_track(&row);
    assert!(
        valid.details.watch.is_some(),
        "Menu destinations are not the row's click target"
    );
    for (field, value) in [
        ("videoId", json!("lmnopqrstuv")),
        ("playlistId", json!("https://example.invalid/playlist")),
        ("playlistId", json!("x".repeat(257))),
        ("playlistId", json!("")),
        ("playlistId", json!(7)),
        ("params", json!("invalid%XX")),
        ("params", json!("unsafe\nvalue")),
        ("params", json!("x".repeat(8193))),
        ("params", json!(7)),
        ("index", json!(-1)),
        ("index", json!(u64::from(u32::MAX) + 1)),
        ("index", json!("2")),
        (
            "watchEndpointMusicSupportedConfigs",
            json!({"watchEndpointMusicConfig":{"musicVideoType":"MUSIC_VIDEO_TYPE_ATV\n"}}),
        ),
    ] {
        let mut invalid = row.clone();
        invalid["musicResponsiveListItemRenderer"]["title"]["runs"][0]["navigationEndpoint"]["watchEndpoint"]
            [field] = value;
        let track = parsed_track(&invalid);
        assert!(
            track.details.watch.is_none(),
            "Invalid {field} must not become a destination"
        );
    }
    let mut conflicting = row.clone();
    conflicting["musicResponsiveListItemRenderer"]["overlay"] = json!({"musicItemThumbnailOverlayRenderer":{"content":{"musicPlayButtonRenderer":{
        "playNavigationEndpoint":{"watchEndpoint":{"videoId":"lmnopqrstuv"}}
    }}}});
    let track = parsed_track(&conflicting);
    assert!(track.details.watch.is_none());
    let mut menu_only = row;
    menu_only["musicResponsiveListItemRenderer"]["title"] = json!({"simpleText":"Song"});
    let track = parsed_track(&menu_only);
    assert!(
        track.details.watch.is_none(),
        "An unrelated menu must never supply a click destination"
    );
}

#[test]
fn playlist_navigation_is_not_its_shuffle_endpoint() {
    let item = json!({"musicTwoRowItemRenderer": {
        "title":{"runs":[{"text":"My mix","navigationEndpoint":{"browseEndpoint":{"browseId":"VLplaylist"}}}]},
        "menu":{"menuRenderer":{"items":[
            {"menuNavigationItemRenderer":{"navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk","playlistId":"RDwrong"}}}},
            {"toggleMenuServiceItemRenderer":{"defaultServiceEndpoint":{"likeEndpoint":{"status":"INDIFFERENT","target":{"playlistId":"playlist"}}}}}
        ]}}
    }});
    let Some(Item::Collection(collection)) = parse_item(&item) else {
        panic!("expected a collection")
    };
    assert_eq!(collection.id, "VLplaylist");
    assert_eq!(collection.details.playlist_id.as_deref(), Some("playlist"));
    assert_eq!(collection.details.saved, Some(true));

    let mut album = item;
    album["musicTwoRowItemRenderer"]["title"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]
        ["browseId"] = json!("MPREalbum");
    album["musicTwoRowItemRenderer"]["menu"]["menuRenderer"]["items"][1]["toggleMenuServiceItemRenderer"]
        ["defaultServiceEndpoint"]["likeEndpoint"]["target"]["playlistId"] = json!("OLAKalbum");
    assert!(
        matches!(parse_item(&album), Some(Item::Collection(c)) if c.details.playlist_id.as_deref() == Some("OLAKalbum"))
    );
}

#[test]
fn playlist_editability_requires_its_own_editor_and_is_not_persisted() {
    let row = |editor_id| {
        json!({"musicTwoRowItemRenderer":{
            "title":{"runs":[{"text":"Saved playlist","navigationEndpoint":{
                "browseEndpoint":{"browseId":"VLPLsaved"}
            }}]},
            "menu":{"menuRenderer":{"items":[{
                "menuNavigationItemRenderer":{"navigationEndpoint":{
                    "playlistEditorEndpoint":{"playlistId":editor_id}
                }}
            }]}}
        }})
    };
    for (editor_id, editable) in [
        (Some("PLsaved"), true),
        (Some("PLother"), false),
        (None, false),
    ] {
        let Some(Item::Collection(collection)) = parse_item(&row(editor_id)) else {
            panic!("expected a playlist");
        };
        assert_eq!(collection.details.editable, editable);
        let mut stored = serde_json::to_value(&collection).unwrap();
        assert!(stored["details"].get("editable").is_none());
        stored["details"]["editable"] = json!(true);
        let restored: Collection = serde_json::from_value(stored).unwrap();
        assert!(!restored.details.editable);
    }
    let mut unrelated = row(Some("PLsaved"));
    unrelated["musicTwoRowItemRenderer"]["title"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]
        ["browseId"] = json!("MPREalbum");
    assert!(
        matches!(parse_item(&unrelated), Some(Item::Collection(collection)) if !collection.details.editable)
    );
}

#[test]
fn duplicate_playlist_occurrences_keep_their_own_ids() {
    for ids in [
        ["occurrence-1", "occurrence-2"],
        ["occurrence-2", "occurrence-1"],
    ] {
        let tracks = playlist_page(&ids, false).tracks();
        let [first, second] = tracks.as_slice() else {
            panic!("expected both copies of the song");
        };
        assert_eq!(first.id, second.id);
        assert_eq!(
            [first, second].map(|track| track.details.set_video_id.as_deref()),
            ids.map(Some)
        );
    }
}

#[test]
fn playback_distinguishes_occurrences_only_within_the_same_playlist() {
    let song = |playlist: &str, occurrence: Option<&str>| {
        let mut row = responsive_song("abcdefghijk", "Song");
        let item = &mut row["musicResponsiveListItemRenderer"];
        item["playlistItemData"]["setVideoId"] = json!(occurrence);
        item["flexColumns"][0]["musicResponsiveListItemFlexColumnRenderer"]["text"]["runs"][0]["navigationEndpoint"]
            ["watchEndpoint"]["playlistId"] = json!(playlist);
        parse_item(&row).unwrap().playable_track().unwrap().clone()
    };
    let row = song("PLone", Some("first"));
    assert!(row.matches_playback(&song("PLone", Some("first"))));
    assert!(!row.matches_playback(&song("PLone", Some("second"))));
    assert!(row.matches_playback(&song("PLtwo", Some("second"))));
    assert!(row.matches_playback(&song("RDmix", None)));
}

#[test]
fn library_feedback_is_separate_from_song_rating() {
    let mut row = json!({"menu":{"menuRenderer":{
        "topLevelButtons":[{"likeButtonRenderer":{"likeStatus":"DISLIKE"}}],
        "items":[
            {"toggleMenuServiceItemRenderer":{
                "defaultIcon":{"iconType":"BOOKMARK_BORDER"},"isToggled":true,
                "defaultServiceEndpoint":{"feedbackEndpoint":{"feedbackToken":"add-song"}},
                "toggledServiceEndpoint":{"feedbackEndpoint":{"feedbackToken":"remove-song"}}
            }},
            {"menuServiceItemRenderer":{
                "icon":{"iconType":"REMOVE_FROM_HISTORY"},
                "serviceEndpoint":{"feedbackEndpoint":{"feedbackToken":"remove-history"}}
            }}
        ]
    }}});
    let details = track_details(&row, &[], "abcdefghijk", None);
    assert_eq!(details.rating, Some(Rating::Dislike));
    assert_eq!(details.in_library, Some(true));
    assert_eq!(details.add_library.as_deref(), Some("add-song"));
    assert_eq!(details.remove_library.as_deref(), Some("remove-song"));
    assert_eq!(details.remove_history.as_deref(), Some("remove-history"));

    let toggle = &mut row["menu"]["menuRenderer"]["items"][0]["toggleMenuServiceItemRenderer"];
    toggle["defaultIcon"]["iconType"] = json!("BOOKMARK");
    toggle["defaultServiceEndpoint"]["feedbackEndpoint"]["feedbackToken"] = json!("remove-song");
    toggle["toggledServiceEndpoint"]["feedbackEndpoint"]["feedbackToken"] = json!("add-song");
    let details = track_details(&row, &[], "abcdefghijk", None);
    assert_eq!(details.add_library.as_deref(), Some("add-song"));
    assert_eq!(details.remove_library.as_deref(), Some("remove-song"));
}

#[test]
fn a_home_card_keeps_the_ways_to_dismiss_it_and_their_undo() {
    let notice = |text: &str, button: Value| {
        json!({"openPopupAction":{"popup":{"notificationActionRenderer":{
            "responseText":{"runs":[{"text":text}]}, "actionButton":button
        }}}})
    };
    let undo = |token: &str, actions: Value| {
        json!({"buttonRenderer":{"text":{"simpleText":"Undo"},"command":{"feedbackEndpoint":{
            "feedbackToken":token,"actions":actions
        }}}})
    };
    let row = json!({"musicTwoRowItemRenderer":{
        "title":{"runs":[{"text":"An album"}]},
        "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}},
        "menu":{"menuRenderer":{"items":[
            {"menuServiceItemRenderer":{
                "text":{"runs":[{"text":"Add to queue"}]},"icon":{"iconType":"ADD_TO_REMOTE_QUEUE"},
                "serviceEndpoint":{"queueAddEndpoint":{}}
            }},
            {"menuServiceItemRenderer":{
                "text":{"runs":[{"text":"Not interested"}]},"icon":{"iconType":"NOT_INTERESTED"},
                "serviceEndpoint":{"feedbackEndpoint":{"feedbackToken":"dismiss","actions":[
                    {"hideEnclosingAction":{"hack":true}},
                    notice("Removed from Home", undo("keep", json!([]))),
                ]}}
            }},
            {"toggleMenuServiceItemRenderer":{
                "defaultText":{"runs":[{"text":"Hide artist recommendations"}]},
                "defaultIcon":{"iconType":"VISIBILITY_OFF"},
                "defaultServiceEndpoint":{"feedbackEndpoint":{"feedbackToken":"hide","actions":[
                    {"hideEnclosingAction":{"hack":true}},
                    notice("Artist will be hidden", undo("unhide", json!([notice("Artist added", json!(null))]))),
                ]}}
            }}
        ]}}
    }});
    let item = parse_item(&row).unwrap();
    let offered: Vec<_> = item
        .dismissals()
        .iter()
        .map(|dismissal| {
            let undo = dismissal.undo.as_ref().unwrap();
            (
                dismissal.label.as_str(),
                dismissal.kind,
                dismissal.token.as_str(),
                dismissal.confirmation.as_str(),
                undo.token.as_str(),
                undo.confirmation.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        offered,
        [
            (
                "Not interested",
                DismissalKind::NotInterested,
                "dismiss",
                "Removed from Home",
                "keep",
                None
            ),
            (
                "Hide artist recommendations",
                DismissalKind::HideCreator,
                "hide",
                "Artist will be hidden",
                "unhide",
                Some("Artist added")
            ),
        ]
    );
}

#[test]
fn a_search_rows_album_comes_from_its_go_to_album_action() {
    let row = json!({"menu":{"menuRenderer":{"items":[
        {"menuNavigationItemRenderer":{"text":{"runs":[{"text":"Go to album"}]},
            "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREb_stay"}}}},
        {"menuNavigationItemRenderer":{"text":{"runs":[{"text":"Go to artist"}]},
            "navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}}
    ]}}});
    let details = track_details(&row, &[], "kTJczUoc26U", None);
    assert_eq!(details.album_id.as_deref(), Some("MPREb_stay"));
}

#[test]
fn byline_artists_take_precedence_over_the_menu() {
    let artist = |id: &str| json!({"text": id, "navigationEndpoint": {"browseEndpoint": {"browseId": id, "params":"byline"}}});
    for (runs, expected) in [
        (vec![json!({"text":"Song • 3:48"})], vec![]),
        (vec![artist("UC")], vec![]),
        (vec![artist("UC/")], vec![]),
        (vec![artist("UCa"), artist("UCb")], vec!["UCa", "UCb"]),
        (vec![artist("UC/"), artist("UCb")], vec!["UCb"]),
        (vec![artist("UCb"), artist("UCa")], vec!["UCb", "UCa"]),
    ] {
        let mut row = json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":"OWiVJMgms9E"}, "flexColumns":[
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"simpleText":"Voyager"}}},
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":runs}}}]
        }});
        let baseline = parsed_track(&row);
        assert_eq!(
            baseline.details.artist_id.as_deref(),
            expected.first().copied()
        );
        let ids: Vec<_> = baseline
            .details
            .links
            .iter()
            .map(|link| link.id.as_str())
            .collect();
        assert_eq!(ids, expected);
        assert!(
            baseline
                .details
                .links
                .iter()
                .all(|link| link.params.as_deref() == Some("byline"))
        );
        for (icon, menu_id, fallback) in [
            ("ARTIST", "UCmenu", Some("UCmenu")),
            ("SHARE", "UCmenu", None),
            ("ARTIST", "UC/", None),
            ("ARTIST", "UC", None),
            ("ARTIST", "MPREalbum", None),
        ] {
            row["musicResponsiveListItemRenderer"]["menu"] = json!({"menuRenderer":{"items":[{"menuNavigationItemRenderer":{
                "icon":{"iconType":icon}, "text":{"simpleText":"Go to artist"},
                "navigationEndpoint":{"browseEndpoint":{"browseId":menu_id}}
            }}]}});
            let with_menu = parsed_track(&row);
            assert_eq!(with_menu.details.links, baseline.details.links);
            assert_eq!(
                with_menu.details.artist_id.as_deref(),
                baseline.details.artist_id.as_deref().or(fallback)
            );
        }
    }
}

#[test]
fn partial_rows_cannot_promote_the_byline_to_a_song_title() {
    let column = |label: &str| json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"simpleText":label}}});
    let row = |first: Value| {
        json!({"musicResponsiveListItemRenderer":{
            "flexColumns":[first, column("Artist")], "playlistItemData":{"videoId":"abcdefghijk"}
        }})
    };
    let tracks = |rows: &[Value]| {
        parse_page(
            &json!({"contents":[{"musicShelfRenderer":{"contents":rows}}]}),
            "Songs",
        )
        .unwrap()
        .tracks()
    };
    let intact = vec![row(column("First")), row(column("Second"))];
    let baseline = tracks(&intact);
    assert_eq!(baseline.len(), 2);
    for first in [
        Value::Null,
        json!({}),
        json!({"musicResponsiveListItemFlexColumnRenderer":{}}),
    ] {
        for at in 0..=2 {
            let mut rows = intact.clone();
            rows.insert(at, row(first.clone()));
            assert_eq!(tracks(&rows), baseline);
        }
    }
}

#[test]
fn toggle_actions_are_not_current_ratings() {
    let mut row = json!({"menu":{"menuRenderer":{"items":[{
        "toggleMenuServiceItemRenderer":{
            "defaultIcon":{"iconType":"FAVORITE"},
            "defaultServiceEndpoint":{"likeEndpoint":{"status":"LIKE","target":{"videoId":"abcdefghijk"}}},
            "toggledServiceEndpoint":{"likeEndpoint":{"status":"INDIFFERENT","target":{"videoId":"abcdefghijk"}}}
        }
    }]}}});
    assert_eq!(
        track_details(&row, &[], "abcdefghijk", None).rating,
        Some(Rating::Indifferent)
    );
    row["menu"]["menuRenderer"]["items"][0]["toggleMenuServiceItemRenderer"]["isToggled"] =
        json!(true);
    assert_eq!(
        track_details(&row, &[], "abcdefghijk", None).rating,
        Some(Rating::Like)
    );
    let toggle = &mut row["menu"]["menuRenderer"]["items"][0]["toggleMenuServiceItemRenderer"];
    toggle["isToggled"] = json!(false);
    toggle["defaultServiceEndpoint"]["likeEndpoint"]["status"] = json!("INDIFFERENT");
    assert_eq!(
        track_details(&row, &[], "abcdefghijk", None).rating,
        Some(Rating::Like)
    );
}

#[test]
fn account_state_is_cleared_on_disk_and_in_memory() {
    let mut details = TrackDetails {
        rating: Some(Rating::Like),
        in_library: Some(true),
        add_library: Some("add-song".into()),
        remove_library: Some("remove-song".into()),
        remove_history: Some("remove-history".into()),
        set_video_id: Some("occurrence-1".into()),
        artist_id: Some("UCartist".into()),
        album_id: Some("MPREalbum".into()),
        credits_id: Some("MPTCabcdefghijk".into()),
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_value(&details).unwrap(),
        json!({
            "artist_id":"UCartist","album_id":"MPREalbum","credits_id":"MPTCabcdefghijk"
        })
    );
    let restored: TrackDetails = serde_json::from_value(json!({
        "rating":"LIKE","in_library":true,"add_library":"stale-add-song",
        "remove_library":"stale-remove-song","remove_history":"stale-history",
        "set_video_id":"stale-occurrence","artist_id":"UCartist","album_id":"MPREalbum","credits_id":"MPTCabcdefghijk"
    }))
    .unwrap();
    assert_eq!(
        restored,
        TrackDetails {
            artist_id: Some("UCartist".into()),
            album_id: Some("MPREalbum".into()),
            credits_id: Some("MPTCabcdefghijk".into()),
            ..Default::default()
        }
    );
    details.clear_account_state();
    assert_eq!(details, restored);
}

#[test]
fn parses_current_search_item_sections() {
    let data = json!({"contents":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[{
        "musicResponsiveListItemRenderer":{"title":{"runs":[{"text":"A song","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}}}]},
            "menu":{"menuRenderer":{"items":[
                {"menuNavigationItemRenderer":{"navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}},
                {"menuNavigationItemRenderer":{"navigationEndpoint":{"browseEndpoint":{"browseId":"MPTCcanonical"}}}}
            ]}}}
    }]}}]}}});
    let tracks = parse_page(&data, "Search").unwrap().tracks();
    assert_eq!(tracks.len(), 1);
    assert_eq!(
        tracks[0].details.credits_id.as_deref(),
        Some("MPTCcanonical")
    );
    assert_eq!(tracks[0].credits_id().as_deref(), Some("MPTCcanonical"));
}

#[test]
fn search_collection_rows_keep_the_services_new_release_badge() {
    let row = json!({"musicResponsiveListItemRenderer":{
        "title":{"runs":[{"text":"The Daily"}]},
        "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREsingle"}},
        "badges":[{"textBadgeRenderer":{"label":{"runs":[{"text":"NEW"}]}}}]
    }});
    assert!(matches!(parse_item(&row), Some(Item::Collection(item)) if item.details.new_release));
}

#[test]
fn a_live_video_row_keeps_its_badge() {
    let row = |badges: Value| {
        parse_item(&json!({"musicResponsiveListItemRenderer":{
            "title":{"runs":[{"text":"lofi hip hop radio"}]},
            "playlistItemData":{"videoId":"abcdefghijk"},
            "badges":badges
        }}))
    };
    let badge = json!([{"liveBadgeRenderer":{"label":{"runs":[{"text":"Live"}]}}}]);
    assert!(matches!(row(badge), Some(Item::Track(track)) if track.details.live));
    assert!(matches!(row(json!([])), Some(Item::Track(track)) if !track.details.live));
}

#[test]
fn music_videos_offer_no_song_credits() {
    let row = |kind: &str| {
        json!({"contents":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[{
            "musicResponsiveListItemRenderer":{"title":{"runs":[{"text":"A video","navigationEndpoint":{"watchEndpoint":{
                "videoId":"abcdefghijk",
                "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":kind}}
            }}}]}}
        }]}}]}}})
    };
    let credits = |kind: &str| parse_page(&row(kind), "Search").unwrap().tracks()[0].credits_id();
    assert_eq!(credits("MUSIC_VIDEO_TYPE_OMV"), None);
    assert_eq!(credits("MUSIC_VIDEO_TYPE_UGC"), None);
    assert_eq!(
        credits("MUSIC_VIDEO_TYPE_ATV").as_deref(),
        Some("MPTCabcdefghijk")
    );
}

#[test]
fn a_song_without_an_artist_does_not_show_its_length_as_one() {
    let row = json!({"musicResponsiveListItemRenderer":{
        "flexColumns":[
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Untitled"}]}}}
        ],
        "fixedColumns":[
            {"musicResponsiveListItemFixedColumnRenderer":{"text":{"runs":[{"text":"3:45"}]}}}
        ],
        "playlistItemData":{"videoId":"abcdefghijk"}
    }});
    let Some(Item::Track(track)) = parse_item(&row) else {
        panic!("expected a song");
    };
    assert_eq!(track.artist, "YouTube Music");
    assert_eq!(track.duration, Some(225));
}

#[test]
fn an_album_that_is_not_out_yet_offers_its_mix_but_no_play() {
    let queue = |id| json!({"watchPlaylistEndpoint":{"playlistId":id}});
    let card = parse_item(&json!({"musicTwoRowItemRenderer":{
        "title":{"runs":[{"text":"Next"}]},
        "subtitle":{"runs":[{"text":"Album out Jan 29"}]},
        "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREb_next"}},
        "thumbnailOverlay":{"musicItemThumbnailOverlayRenderer":{"content":{"musicPlayButtonRenderer":{"playNavigationEndpoint":queue("OLAK5uy_next")}}}},
        "thumbnailOverlays":[{"overlay":{"thumbnailBadgeViewModel":{"text":"Coming soon"}}}],
        "menu":{"menuRenderer":{"items":[{"menuNavigationItemRenderer":{"icon":{"iconType":"MIX"},"navigationEndpoint":queue("RDAMPLOLAK5uy_next")}}]}},
    }}))
    .unwrap();
    let Item::Collection(card) = card else {
        panic!("expected an album")
    };
    let page = parse_page(
        &json!({"contents":[{"musicResponsiveHeaderRenderer":{
            "title":{"runs":[{"text":"Next"}]},
            "subtitle":{"runs":[{"text":"Upcoming Album"},{"text":" • "},{"text":"2027"}]},
            "countdownTimer":{"countdownTimerViewModel":{"countdownEndTimestampMs":"1801198800000"}},
            "buttons":[{"buttonRenderer":{"icon":{"iconType":"MIX"},"navigationEndpoint":queue("RDAMPLOLAK5uy_next")}}],
        }}]}),
        "Next",
    )
    .unwrap();
    for details in [&card.details, &page.header.unwrap().collection] {
        assert!(details.upcoming);
        assert!(details.play.is_none());
        assert_eq!(
            details.mix.as_ref().unwrap().playlist_id(),
            Some("RDAMPLOLAK5uy_next")
        );
    }
}
