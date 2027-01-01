use super::*;
use crate::catalog::{
    json::description_links,
    podcast::{apply_episode_page, episode_chapters},
};
use anyhow::{Context, Result};
use serde_json::{Value, json};

#[test]
fn explore_episode_has_distinct_page_show_and_play_destinations() {
    let value =
        serde_json::from_str(include_str!("../../fixtures/explore/popular-episode.json")).unwrap();
    let track = parsed_track(&value);
    let episode = track.details.episode.unwrap();
    let page = episode.page_link.unwrap();
    let show = episode.show_link.unwrap();
    assert_eq!(track.id, "9c1NuAj_vxg");
    assert_eq!(page.id, "MPED9c1NuAj_vxg");
    assert_eq!(page.title, track.title);
    assert_eq!(show.id, "MPSPPLCqGc7uWCn7ug7v2c-3O3OJLYTmdoeh-E");
    assert_eq!(show.title, "The No Jumper Show");
    assert_eq!(episode.show_id.as_deref(), Some(show.id.as_str()));
}

#[test]
fn explore_episode_keeps_show_identity_when_browse_params_are_invalid() {
    let mut value: Value =
        serde_json::from_str(include_str!("../../fixtures/explore/popular-episode.json")).unwrap();
    value["musicMultiRowListItemRenderer"]["secondTitle"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]
        ["params"] = json!("%");
    let track = parsed_track(&value);
    assert_eq!(track.artist, "The No Jumper Show");
    let episode = track.details.episode.unwrap();
    assert_eq!(
        episode.show_id.as_deref(),
        Some("MPSPPLCqGc7uWCn7ug7v2c-3O3OJLYTmdoeh-E")
    );
    assert!(episode.show_link.is_none());
}

#[test]
fn episode_notes_link_timestamps_and_hashtags_in_their_text() -> Result<()> {
    let response =
        serde_json::from_str(include_str!("../../fixtures/podcasts/timestamp-notes.json"))?;
    let track = episode_header(&response, "9c1NuAj_vxg")?;
    let notes = track.details.episode.context("missing episode notes")?;
    let links: Vec<_> = notes
        .description_links
        .iter()
        .map(|(range, link)| (notes.description.get(range.clone()).unwrap(), link))
        .collect();
    assert_eq!(
        links,
        [
            ("00:00", &EpisodeNoteLink::Timestamp(0)),
            ("07:16", &EpisodeNoteLink::Timestamp(436)),
            (
                "#ShannonSharpe",
                &EpisodeNoteLink::Search("#shannonsharpe".into())
            ),
        ]
    );
    Ok(())
}

#[test]
fn an_episode_page_says_when_it_is_live() -> Result<()> {
    let mut response: Value =
        serde_json::from_str(include_str!("../../fixtures/podcasts/timestamp-notes.json"))?;
    assert!(!episode_header(&response, "9c1NuAj_vxg")?.details.live);
    let header = response
        .pointer_mut("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer")
        .context("missing header")?;
    header["subtitleBadge"] = json!([{"liveBadgeRenderer":{"label":{"runs":[{"text":"Live"}]}}}]);
    assert!(episode_header(&response, "9c1NuAj_vxg")?.details.live);
    Ok(())
}

#[test]
fn episode_notes_keep_timestamps_on_their_text_after_repeated_spaces() -> Result<()> {
    let mut response: Value =
        serde_json::from_str(include_str!("../../fixtures/podcasts/timestamp-notes.json"))?;
    let runs = response
        .pointer_mut("/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents/0/musicDescriptionShelfRenderer/description/runs")
        .and_then(Value::as_array_mut)
        .context("missing notes")?;
    runs.insert(0, json!({"text": "Chapters     below\n"}));
    let notes = episode_header(&response, "9c1NuAj_vxg")?
        .details
        .episode
        .context("missing episode notes")?;
    let (range, _) = &notes.description_links[0];
    assert_eq!(notes.description.get(range.clone()), Some("00:00"));
    Ok(())
}

#[test]
fn episodes_keep_public_metadata_and_known_show_association() {
    let row = episode_row();
    let mut page = parse_page(
        &json!({"contents":[{"musicShelfRenderer":{"contents":[row.clone()]}}]}),
        "The show",
    )
    .unwrap();
    apply_episode_page(&mut page, &json!({}), "MPSPPLshow").unwrap();
    let track = page.tracks().pop().unwrap();
    let episode = track.details.episode.as_ref().unwrap();
    assert_eq!(track.id, "abcdefghijk");
    assert_eq!(track.artist, "The show");
    assert_eq!(track.duration, None);
    assert_eq!(episode.show_id.as_deref(), Some("MPSPPLshow"));
    assert_eq!(episode.description, "Episode summary");
    assert_eq!(episode.subtitle, "42K views • 2d ago");
    assert_eq!(episode.duration_text, "2 hr 32 min");
    assert_eq!(episode.watch_params.as_deref(), Some("issued-params%3D"));
    assert_eq!(track.credits_id(), None);

    let mut linked = row;
    linked["musicMultiRowListItemRenderer"]["secondTitle"] = json!({"runs":[{
        "text":"A different show","navigationEndpoint":{"browseEndpoint":{"browseId":"MPSPPLother"}}
    }]});
    let track = parsed_track(&linked);
    assert_eq!(track.artist, "A different show");
    assert_eq!(
        track.details.episode.unwrap().show_id.as_deref(),
        Some("MPSPPLother")
    );
}

#[test]
fn episode_notes_link_the_service_url_from_the_correct_text() {
    let description = json!({"runs":[
        {"text":"Café "},
        {"text":"local file", "navigationEndpoint":{"urlEndpoint":{"url":"file:///home/example"}}},
        {"text":" · "},
        {"text":"show...", "navigationEndpoint":{"urlEndpoint":{"url":"https://example.com/show/episode"}}}
    ]});
    let links = description_links(&description);
    assert_eq!(links.len(), 1);
    let (range, url) = &links[0];
    assert_eq!(text(&description).get(range.clone()), Some("show..."));
    assert_eq!(url.as_str(), "https://example.com/show/episode");
}

#[test]
fn episode_pages_use_the_matching_header_and_scoped_description() {
    let response = episode_response();
    let mut page = parse_page(&response, "Episode").unwrap();
    apply_episode_page(&mut page, &response, "MPEDabcdefghijk").unwrap();
    assert_eq!(page.title, "An episode");
    assert_eq!(page.tracks().len(), 1);
    assert_eq!(page.tracks()[0].artist, "The show");
    assert_eq!(
        page.description,
        "The full episode description.\n04:05 First topic"
    );
    assert_eq!(
        page.tracks()[0]
            .details
            .episode
            .as_ref()
            .unwrap()
            .description,
        page.description
    );
    assert_eq!(
        page.tracks()[0].details.episode.as_ref().unwrap().chapters,
        [Chapter {
            title: "First topic".into(),
            start_seconds: 245,
        }]
    );
    assert!(!page.editable && page.continuation.is_none());
    assert!(episode_header(&response, "lmnopqrstuv").is_err());

    let mut unrelated = response.clone();
    unrelated["contents"]["twoColumnBrowseResultsRenderer"]["secondaryContents"] = json!({});
    assert!(
        episode_header(&unrelated, "abcdefghijk")
            .unwrap()
            .details
            .episode
            .unwrap()
            .description
            .is_empty()
    );
    assert!(
        episode_header(&unrelated, "abcdefghijk")
            .unwrap()
            .details
            .episode
            .unwrap()
            .chapters
            .is_empty()
    );
    assert!(BrowseLink::new("MPEDinvalid", "Episode").body().is_err());
}

#[test]
fn chapter_offsets_are_authoritative_with_narrow_zero_defaults_and_stable_deduplication() {
    let video = "abcdefghijk";
    let description = json!({"runs":[
        chapter_link("00:00",None,video), {"text":" - Introduction\n"},
        chapter_link("99:59",Some(json!(15)),video), {"text":" - "}, {"text":"A service offset\n"},
        chapter_link("0:00",None,video), {"text":" Duplicate introduction\n"},
        chapter_link("00:03",Some(json!(3)),video), {"text":" Earlier in service order\n"},
        chapter_link("00:15",Some(json!(15)),video), {"text":" Duplicate offset\n"}
    ]});
    assert_eq!(
        episode_chapters(&description, video),
        [
            Chapter {
                title: "Introduction".into(),
                start_seconds: 0
            },
            Chapter {
                title: "A service offset".into(),
                start_seconds: 15
            },
            Chapter {
                title: "Earlier in service order".into(),
                start_seconds: 3
            },
        ]
    );
    for label in ["0:00", "00:00", "0:00:00", "00:00:00"] {
        let description = json!({"runs":[chapter_link(label,None,video),{"text":" Beginning"}]});
        assert_eq!(episode_chapters(&description, video)[0].start_seconds, 0);
    }
}

#[test]
fn chapter_links_require_matching_video_valid_offsets_and_plain_same_line_titles() {
    let video = "abcdefghijk";
    for offset in [
        json!(-1),
        json!(1.5),
        json!("12"),
        json!(true),
        Value::Null,
        json!(u64::from(u32::MAX) + 1),
    ] {
        let description =
            json!({"runs":[chapter_link("00:00",Some(offset),video),{"text":" Invalid offset"}]});
        assert!(episode_chapters(&description, video).is_empty());
    }
    for label in ["00:15", "Watch this episode"] {
        let description =
            json!({"runs":[chapter_link(label,None,video),{"text":" No issued position"}]});
        assert!(episode_chapters(&description, video).is_empty());
    }
    let description = json!({"runs":[
        chapter_link("00:15",Some(json!(15)),"lmnopqrstuv"),{"text":" Wrong video\n"},
        chapter_link("00:20",Some(json!(20)),video),{"text":"\nTitle on another line\n"},
        chapter_link("00:25\n",Some(json!(25)),video),{"text":" Split timestamp line\n"},
        chapter_link("00:30",Some(json!(30)),video),{"text":"Linked title","navigationEndpoint":{"urlEndpoint":{"url":"https://example.invalid"}}},
        {"text":"00:45 - Plain text is not a chapter\n"},
        chapter_link("An explicit zero",Some(json!(0)),video),{"text":" A valid title"}
    ]});
    assert_eq!(
        episode_chapters(&description, video),
        [Chapter {
            title: "A valid title".into(),
            start_seconds: 0
        }]
    );
    assert!(
        episode_chapters(
            &json!({"nested":{"runs":[chapter_link("00:00",None,video),{"text":" Unrelated"}]}}),
            video
        )
        .is_empty()
    );
}

#[test]
fn malformed_episode_playback_is_not_downgraded_to_music() {
    for params in [
        json!("untrusted\nparams"),
        json!("%XY"),
        json!(42),
        json!("A".repeat(8193)),
    ] {
        let mut row = episode_row();
        row["musicMultiRowListItemRenderer"]["onTap"]["watchEndpoint"]["params"] = params;
        assert!(parse_item(&row).is_none());
    }
    let mut row = episode_row();
    row["musicMultiRowListItemRenderer"]["playlistItemData"] = json!({"videoId":"lmnopqrstuv"});
    assert!(parse_item(&row).is_none());
    let mut response = episode_response();
    *response.pointer_mut("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer/buttons/0/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType").unwrap() = json!("MUSIC_VIDEO_TYPE_ATV");
    assert!(episode_header(&response, "abcdefghijk").is_err());
}

#[test]
fn episode_metadata_persists_without_playback_params_or_account_progress() {
    let mut track = parsed_track(&episode_row());
    let serialized = serde_json::to_value(&track).unwrap();
    let encoded = serialized.to_string();
    assert!(!encoded.contains("issued-params") && !encoded.contains("synthetic-progress-secret"));
    assert!(!encoded.contains("playbackProgressPercentage"));
    assert!(!format!("{:?}", track).contains("issued-params"));
    let restored: Track = serde_json::from_value(serialized).unwrap();
    let episode = restored.details.episode.as_ref().unwrap();
    assert!(episode.watch_params.is_none());
    assert!(episode.page_link.is_none());
    assert!(episode.show_link.is_none());
    assert_eq!(episode.description, "Episode summary");
    track.details.clear_account_state();
    // Display links come from the live row.
    let episode = track.details.episode.as_mut().unwrap();
    assert!(episode.page_link.is_some());
    episode.page_link = None;
    track.details.byline = None;
    track.details.credits = Some(Credits::default());
    assert_eq!(track, restored);
}

#[test]
fn show_continuations_inherit_association_without_overwriting_linked_shows() {
    let catalog = Catalog::new().unwrap();
    let first = json!({"contents":[{"musicShelfRenderer":{
        "contents":[episode_row()],
        "continuations":[{"nextContinuationData":{"continuation":"first-show-page"}}]
    }}]});
    let mut page = parse_page(&first, "The show").unwrap();
    apply_episode_page(&mut page, &first, "MPSPPLshow").unwrap();
    let first = catalog
        .bind_page(page, &first, None)
        .unwrap()
        .continuation
        .unwrap();
    assert_eq!(first.show, Some(("MPSPPLshow".into(), "The show".into())));
    let mut linked = episode_row();
    linked["musicMultiRowListItemRenderer"]["secondTitle"] = json!({"runs":[{
        "text":"A linked show","navigationEndpoint":{"browseEndpoint":{"browseId":"MPSPPLother"}}
    }]});
    let response = json!({"continuationContents":{"musicShelfContinuation":{
        "contents":[episode_row(), linked],
        "continuations":[{"nextContinuationData":{"continuation":"next-show-page"}}]
    }}});
    let continued = catalog
        .bind_page(
            parse_page(&response, "More music").unwrap(),
            &response,
            Some(&first),
        )
        .unwrap();
    let shows = |page: &Page| {
        page.tracks()
            .into_iter()
            .map(|track| {
                (
                    track.artist,
                    track.details.episode.unwrap().show_id.unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    let inherited = ("The show".to_owned(), "MPSPPLshow".to_owned());
    assert_eq!(
        shows(&continued),
        [
            inherited.clone(),
            ("A linked show".into(), "MPSPPLother".into())
        ]
    );
    let next = continued.continuation.unwrap();
    assert_eq!(next.show, first.show);
    assert_eq!(next.token(), "next-show-page");
    let terminal = json!({"continuationContents":{"musicShelfContinuation":{
        "contents":[episode_row()]
    }}});
    let final_page = catalog
        .bind_page(
            parse_page(&terminal, "More music").unwrap(),
            &terminal,
            Some(&next),
        )
        .unwrap();
    assert!(final_page.continuation.is_none());
    assert_eq!(shows(&final_page), [inherited]);
}

#[test]
fn podcast_reload_keeps_sort_and_can_clear_an_empty_filter() {
    let page = parse_page(&podcast_reload_fixture("Oldest", true), "More music").unwrap();

    assert!(page.playlist_sort[0].selected);
    assert_eq!(page.playlist_sort[0].label, "Oldest");
    let podcast = page.podcast.unwrap();
    assert_eq!(
        podcast.empty.as_deref(),
        Some("No episodes match the filters you applied.")
    );
    assert!(podcast.chips[0].selected);
    assert_eq!(
        podcast.chips[0].reload.as_ref().unwrap().token(),
        "clear-filter"
    );
}

#[test]
fn episode_header_parses_saved_for_later_toggle_and_clears_on_account_reset() -> Result<()> {
    let mut response: Value =
        serde_json::from_str(include_str!("../../fixtures/podcasts/timestamp-notes.json"))?;
    let mut track = episode_header(&response, "9c1NuAj_vxg")?;
    assert_eq!(
        track
            .details
            .episode
            .as_ref()
            .context("missing episode")?
            .saved_for_later,
        Some(false)
    );

    *response
        .pointer_mut("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer/buttons/0/toggleButtonRenderer/isToggled")
        .context("missing toggleButtonRenderer")? = json!(true);
    let toggled = episode_header(&response, "9c1NuAj_vxg")?;
    assert_eq!(
        toggled
            .details
            .episode
            .as_ref()
            .context("missing episode")?
            .saved_for_later,
        Some(true)
    );

    // Signed-in defaultServiceEndpoint targeting playlistId "SE" is recognized even without icons.
    let mut endpoint_only = episode_response();
    endpoint_only
        .pointer_mut("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer/buttons")
        .and_then(Value::as_array_mut)
        .context("missing buttons")?
        .insert(
            0,
            json!({
                "toggleButtonRenderer": {
                    "isToggled": true,
                    "defaultServiceEndpoint": {
                        "playlistEditEndpoint": {
                            "playlistId": "SE",
                            "actions": [{"action": "ACTION_ADD_VIDEO", "addedVideoId": "abcdefghijk"}]
                        }
                    }
                }
            }),
        );
    let parsed_endpoint_only = episode_header(&endpoint_only, "abcdefghijk")?;
    assert_eq!(
        parsed_endpoint_only
            .details
            .episode
            .as_ref()
            .context("missing episode")?
            .saved_for_later,
        Some(true)
    );

    assert_eq!(
        episode_header(&episode_response(), "abcdefghijk")?
            .details
            .episode
            .context("missing episode")?
            .saved_for_later,
        None
    );

    // Account reset clears saved_for_later and omits it from serialized Track JSON.
    track.details.clear_account_state();
    assert_eq!(
        track
            .details
            .episode
            .as_ref()
            .context("missing episode")?
            .saved_for_later,
        None
    );
    assert!(
        !serde_json::to_value(&track)?
            .to_string()
            .contains("saved_for_later")
    );
    Ok(())
}
