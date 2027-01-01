use super::{
    credits::{self, Credits},
    items::{live, track_details},
    json::{
        duration, entries, external_url, find, preformatted_text, run_browse_id,
        secondary_sections, text, thumbnail, valid_service_params, valid_show_id, valid_video_id,
    },
    types::{
        Chapter, Continuation, EpisodeContext, EpisodeNoteLink, Item, Page, PodcastFilters, Shelf,
        ShelfLayout, SortChoice, Track,
    },
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::HashSet;

pub(crate) const PODCAST_EPISODE: &str = "MUSIC_VIDEO_TYPE_PODCAST_EPISODE";

pub(crate) fn episode_context(
    row: &Value,
    video_id: &str,
    runs: &[&Value],
) -> Result<Option<Box<EpisodeContext>>> {
    let endpoint = [
        row.pointer("/onTap/watchEndpoint"),
        row.pointer("/navigationEndpoint/watchEndpoint"),
        row.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint"),
    ]
    .into_iter()
    .flatten()
    .chain(
        entries(&row["buttons"])
            .filter_map(|button| button.pointer("/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint")),
    )
    .find(|endpoint| {
        endpoint.pointer("/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType")
            .and_then(Value::as_str) == Some(PODCAST_EPISODE)
    });
    let Some(endpoint) = endpoint else {
        return Ok(None);
    };
    ensure!(
        valid_video_id(video_id) && endpoint["videoId"].as_str() == Some(video_id),
        "YouTube Music returned playback details for a different episode"
    );
    let watch_params = endpoint
        .get("params")
        .map(|params| {
            params
                .as_str()
                .filter(|params| !params.is_empty() && valid_service_params(params))
                .map(str::to_owned)
                .context("YouTube Music returned invalid episode playback parameters")
        })
        .transpose()?;
    let show_id = runs
        .iter()
        .find_map(|run| run_browse_id(run).filter(|id| valid_show_id(id)));
    let show_link = show_id.and_then(|id| {
        runs.iter()
            .filter(|run| run_browse_id(run) == Some(id))
            .find_map(|run| credits::run_link(run))
    });
    let progress = row
        .pointer("/playbackProgress/musicPlaybackProgressRenderer")
        .or_else(|| row.pointer("/progress/musicPlaybackProgressRenderer"));
    let duration_text = progress
        .map(|progress| text(&progress["durationText"]))
        .filter(|duration| !duration.is_empty())
        .unwrap_or_else(|| text(&row["lengthText"]))
        .trim_start_matches([' ', '•'])
        .to_owned();
    Ok(Some(Box::new(EpisodeContext {
        show_id: show_id.map(str::to_owned),
        show_link,
        description: preformatted_text(&row["description"]),
        subtitle: text(&row["subtitle"]),
        duration_text,
        chapters: Vec::new(),
        watch_params,
        ..Default::default()
    })))
}

fn episode_saved_for_later(header: &Value) -> Option<bool> {
    entries(&header["buttons"])
        .filter_map(|button| button.get("toggleButtonRenderer"))
        .find(|toggle| {
            matches!(
                toggle
                    .pointer("/defaultIcon/iconType")
                    .and_then(Value::as_str),
                Some("ADD_CIRCLE" | "PLAYLIST_ADD_CHECK")
            ) || matches!(
                toggle
                    .pointer("/toggledIcon/iconType")
                    .and_then(Value::as_str),
                Some("ADD_CIRCLE" | "PLAYLIST_ADD_CHECK")
            ) || toggle
                .pointer("/defaultServiceEndpoint/playlistEditEndpoint/playlistId")
                .and_then(Value::as_str)
                == Some("SE")
                || toggle
                    .pointer("/toggledServiceEndpoint/playlistEditEndpoint/playlistId")
                    .and_then(Value::as_str)
                    == Some("SE")
        })
        .map(|toggle| toggle["isToggled"].as_bool().unwrap_or(false))
}

pub(crate) fn episode_header(data: &Value, video_id: &str) -> Result<Track> {
    ensure!(
        valid_video_id(video_id),
        "This episode has an invalid video ID"
    );
    let header = data.pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer")
        .context("YouTube Music returned no episode header")?;
    let runs: Vec<_> = entries(&header["straplineTextOne"]["runs"]).collect();
    let mut episode = episode_context(header, video_id, &runs)?
        .context("YouTube Music returned no podcast episode playback details")?;
    episode.saved_for_later = episode_saved_for_later(header);
    let description = data
        .pointer("/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents")
        .and_then(Value::as_array)
        .and_then(|sections| sections.iter().find_map(|section| {
            section.pointer("/musicDescriptionShelfRenderer/description")
        }));
    episode.description = description.map(preformatted_text).unwrap_or_default();
    if let Some(description) = description {
        episode.description_links = episode_note_links(description, video_id);
        episode.chapters = episode_chapters(description, video_id);
    }
    let title = text(&header["title"]);
    ensure!(
        !title.trim().is_empty(),
        "YouTube Music returned an unnamed episode"
    );
    let artist = text(&header["straplineTextOne"]);
    let mut details = track_details(
        header,
        &runs,
        video_id,
        Some(Credits::parse(&[&header["straplineTextOne"]], false)),
    );
    details.episode = Some(episode);
    details.live = live(header);
    Ok(Track {
        id: video_id.to_owned(),
        title,
        artist: if artist.is_empty() {
            "Podcast".into()
        } else {
            artist
        },
        album: None,
        duration: details
            .episode
            .as_ref()
            .and_then(|episode| duration(&episode.duration_text)),
        thumbnail: thumbnail(&header["thumbnail"]),
        details,
    })
}

fn episode_timestamp(run: &Value, video_id: &str) -> Option<u32> {
    let endpoint = run.pointer("/navigationEndpoint/watchEndpoint")?;
    let label = run["text"].as_str()?;
    if endpoint["videoId"].as_str()? != video_id || label.is_empty() || label.contains(['\n', '\r'])
    {
        return None;
    }
    link_start(endpoint, label)
}

/// The second a link in text jumps to. YouTube leaves out the start for `0:00`, just as it does
/// for a link to a whole video.
pub(crate) fn link_start(watch: &Value, label: &str) -> Option<u32> {
    match watch.get("startTimeSeconds") {
        Some(seconds) => u32::try_from(seconds.as_u64()?).ok(),
        None => matches!(label, "0:00" | "00:00" | "0:00:00" | "00:00:00").then_some(0),
    }
}

fn episode_note_links(
    description: &Value,
    video_id: &str,
) -> Vec<(std::ops::Range<usize>, EpisodeNoteLink)> {
    if description["simpleText"].is_string() {
        return Vec::new();
    }
    let mut offset = 0;
    entries(&description["runs"])
        .filter_map(|run| {
            let start = offset;
            offset += run["text"].as_str()?.len();
            let endpoint = &run["navigationEndpoint"];
            let link = external_url(&endpoint["urlEndpoint"]["url"])
                .map(EpisodeNoteLink::External)
                .or_else(|| episode_timestamp(run, video_id).map(EpisodeNoteLink::Timestamp))
                .or_else(|| {
                    let query = endpoint["searchEndpoint"]["query"].as_str()?.trim();
                    (!query.is_empty()).then(|| EpisodeNoteLink::Search(query.to_owned()))
                })?;
            (start < offset).then_some((start..offset, link))
        })
        .collect()
}

pub(super) fn episode_chapters(description: &Value, video_id: &str) -> Vec<Chapter> {
    let Some(runs) = description["runs"].as_array() else {
        return Vec::new();
    };
    let mut chapters = Vec::new();
    let mut starts = HashSet::new();
    for (index, run) in runs.iter().enumerate() {
        let Some(start_seconds) = episode_timestamp(run, video_id) else {
            continue;
        };
        let mut title = String::new();
        for following in &runs[index + 1..] {
            if following.get("navigationEndpoint").is_some() {
                break;
            }
            let Some(text) = following["text"].as_str() else {
                break;
            };
            if let Some((line, _)) = text.split_once(['\n', '\r']) {
                title.push_str(line);
                break;
            }
            title.push_str(text);
        }
        let title = title.trim().trim_start_matches('-').trim();
        if !title.is_empty() && starts.insert(start_seconds) {
            chapters.push(Chapter {
                title: title.to_owned(),
                start_seconds,
            });
        }
    }
    chapters
}

pub(super) fn apply_episode_page(page: &mut Page, data: &Value, browse_id: &str) -> Result<()> {
    if let Some(video_id) = browse_id.strip_prefix("MPED") {
        let track = episode_header(data, video_id)?;
        page.title = track.title.clone();
        page.description = track
            .details
            .episode
            .as_ref()
            .context("YouTube Music returned no podcast episode details")?
            .description
            .clone();
        page.shelves = vec![Shelf {
            items: vec![Item::from(track)],
            layout: ShelfLayout::Songs,
            ..Default::default()
        }];
        page.continuation = None;
        page.editable = false;
        return Ok(());
    }
    if valid_show_id(browse_id) {
        associate_show(page, browse_id, &page.title.clone());
    }
    Ok(())
}

pub(super) fn associate_show(page: &mut Page, show_id: &str, title: &str) {
    for item in page.shelves.iter_mut().flat_map(|shelf| &mut shelf.items) {
        if let Some(track) = item.track_mut()
            && let Some(episode) = &mut track.details.episode
            && episode.show_id.is_none()
        {
            episode.show_id = Some(show_id.to_owned());
            track.artist = title.to_owned();
        }
    }
    let reloads = page.playlist_sort.iter_mut().chain(
        page.podcast
            .iter_mut()
            .flat_map(|podcast| &mut podcast.chips),
    );
    for continuation in page
        .continuation
        .iter_mut()
        .chain(reloads.filter_map(|choice| choice.reload.as_mut()))
    {
        continuation.show = Some((show_id.to_owned(), title.to_owned()));
    }
}

pub(super) fn podcast_controls(data: &Value) -> Option<(Vec<SortChoice>, PodcastFilters)> {
    let section = secondary_sections(data)?;
    let chips = || {
        entries(&section["header"]["chipCloudRenderer"]["chips"])
            .filter_map(|chip| chip.get("chipCloudChipRenderer"))
    };
    let reload = |command: &Value| {
        let endpoint = command.get("browseSectionListReloadEndpoint")?;
        if !valid_show_id(endpoint["targetId"].as_str()?.strip_prefix("browse-feed")?) {
            return None;
        }
        let token = endpoint
            .pointer("/continuation/reloadContinuationData/continuation")?
            .as_str()?;
        (!token.is_empty()).then(|| Continuation::new(token))
    };
    let (sort, menu) = chips().find_map(|chip| {
        Some((
            text(&chip["text"]),
            chip.pointer("/navigationEndpoint/openPopupAction/popup/menuPopupRenderer/items")?,
        ))
    })?;
    let sort_choices = entries(menu)
        .filter_map(|entry| {
            let item = entry.get("menuNavigationItemRenderer")?;
            let label = text(&item["text"]);
            (!label.is_empty()).then_some(SortChoice {
                selected: label == sort,
                label,
                reload: Some(reload(&item["navigationEndpoint"])?),
            })
        })
        .collect::<Vec<_>>();
    if sort_choices.is_empty() {
        return None;
    }
    let chips = chips()
        .filter_map(|chip| {
            let selected = chip["isSelected"].as_bool()?;
            let label = text(&chip["text"]);
            let command = if selected {
                "onDeselectedCommand"
            } else {
                "navigationEndpoint"
            };
            (!label.is_empty()).then_some(SortChoice {
                label,
                selected,
                reload: Some(reload(&chip[command])?),
            })
        })
        .collect();
    let contents = data
        .pointer("/continuationContents/musicShelfContinuation/contents")
        .unwrap_or(&section["contents"]);
    let empty = find(contents, "messageRenderer")
        .map(|message| text(&message["text"]))
        .filter(|message| !message.is_empty());
    Some((
        sort_choices,
        PodcastFilters {
            chips,
            empty,
            reload: None,
        },
    ))
}
