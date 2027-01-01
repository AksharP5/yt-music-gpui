use super::{
    credits::Credits,
    items::{collection_details, owned_continuation, parse_shelves, wide_thumbnail},
    json::{description_links, entries, find, find_each, preformatted_text, text, thumbnail},
    playlist::{playlist_header_playback, playlist_sort},
    podcast::podcast_controls,
    types::{
        ArtistRecommendations, ArtistSubscription, BrowseChoice, BrowseLink, Continuation,
        DescriptionSection, HeaderArtist, LibraryFilters, Page, PageHeader, PlaylistTarget,
        SortChoice,
    },
};
use anyhow::{Result, bail};
use serde_json::Value;
use std::sync::Arc;

pub fn parse_page(data: &Value, fallback_title: &str) -> Result<Page> {
    parse_browse_page(data, fallback_title, false)
}

pub(super) fn parse_browse_page(data: &Value, fallback_title: &str, append: bool) -> Result<Page> {
    let mut shelves = Vec::new();
    parse_shelves(data, &mut shelves);
    const HEADERS: [&str; 3] = [
        "musicResponsiveHeaderRenderer",
        "musicDetailHeaderRenderer",
        "musicImmersiveHeaderRenderer",
    ];
    let [
        editable_header,
        responsive_header,
        detail_header,
        immersive_header,
        playlist_shelf,
        playlist_continuation,
        next_continuation,
        continuation_command,
        description_shelf,
    ] = find_each(
        data,
        [
            "musicEditablePlaylistDetailHeaderRenderer",
            HEADERS[0],
            HEADERS[1],
            HEADERS[2],
            "musicPlaylistShelfRenderer",
            "musicPlaylistShelfContinuation",
            "nextContinuationData",
            "continuationCommand",
            "musicDescriptionShelfRenderer",
        ],
    );
    let edit_metadata = editable_header
        .and_then(|header| header.pointer("/editHeader/musicPlaylistEditHeaderRenderer"));
    let header = match editable_header {
        Some(editable) => HEADERS.iter().find_map(|key| find(editable, key)),
        None => responsive_header.or(detail_header).or(immersive_header),
    };
    // A user's channel names itself beside its photo, with Subscribe but no artist hero.
    let profile_header = data
        .pointer("/header/musicVisualHeaderRenderer")
        .filter(|_| header.is_none());
    let header = header.or(profile_header);
    let artist_header = data
        .pointer("/header/musicImmersiveHeaderRenderer")
        .or(profile_header);
    let subscription_button = artist_header
        .and_then(|header| header.pointer("/subscriptionButton/subscribeButtonRenderer"))
        .filter(|button| ArtistSubscription::from_button(button).is_ok());
    let artist_action = |button: &str, icon: &str| {
        let button = &artist_header?[button]["buttonRenderer"];
        if button["icon"]["iconType"] != icon {
            return None;
        }
        PlaylistTarget::from_navigation(&button["navigationEndpoint"]).map(Arc::new)
    };
    let subscribed = subscription_button.and_then(|button| button["subscribed"].as_bool());
    // Pages behind a shelf's More button name the shelf only in a plain title header.
    let title = header
        .or_else(|| data.pointer("/header/musicHeaderRenderer"))
        .map(|header| text(&header["title"]))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_title.to_owned());
    let description_value = edit_metadata
        .and_then(|header| header.get("description"))
        .or_else(|| {
            let description = header?.get("description")?;
            description
                .pointer("/musicDescriptionShelfRenderer/description")
                .or(Some(description))
        });
    let description = description_value.map(preformatted_text).unwrap_or_default();
    let playlist_shelf = playlist_shelf.or(playlist_continuation);
    let continuation = match playlist_shelf
        .or_else(|| data.pointer("/continuationContents/sectionListContinuation"))
        .or_else(|| data.get("sectionListContinuation"))
    {
        Some(owner) => owned_continuation(owner),
        None if editable_header.is_some() => None,
        None => next_continuation
            .and_then(|v| v["continuation"].as_str())
            .or_else(|| continuation_command.and_then(|v| v["token"].as_str()))
            .filter(|token| !token.is_empty())
            .map(Continuation::new),
    };
    if shelves.is_empty()
        && find(data, "contents").is_none()
        && !(append && data["responseContext"].is_object())
    {
        bail!("YouTube Music returned no music. Try again or open a different collection.");
    }
    let (playlist_sort, podcast) = podcast_controls(data).map_or_else(
        || (playlist_sort(data, playlist_shelf), None),
        |(sort, filters)| (sort, Some(filters)),
    );
    let about = entries(&data["contents"]["sectionListRenderer"]["contents"])
        .find_map(|section| section.get("musicDescriptionShelfRenderer"))
        .and_then(|shelf| {
            let description = preformatted_text(&shelf["description"]);
            if description.trim().is_empty() {
                return None;
            }
            let title = text(&shelf["header"]);
            let subheader = Some(text(&shelf["subheader"])).filter(|s| !s.trim().is_empty());
            let footer = Some(text(&shelf["footer"])).filter(|s| !s.trim().is_empty());
            Some(DescriptionSection {
                title,
                subheader,
                description,
                links: description_links(&shelf["description"]),
                footer,
            })
        });
    // A collaborative playlist names its people only for screen readers.
    let owner = [
        "/facepile/avatarStackViewModel/text/content",
        "/facepile/avatarStackViewModel/rendererContext/accessibilityContext/label",
    ]
    .into_iter()
    .filter_map(|path| header?.pointer(path)?.as_str())
    .map(str::trim)
    .find(|owner| !owner.is_empty())
    .unwrap_or_default()
    .to_owned();
    let mut page = Page {
        title,
        header: header.map(|header| PageHeader {
            collection: {
                let mut details = collection_details(header, "");
                if editable_header.is_none()
                    && let Some((shuffled, play, shuffle)) = playlist_header_playback(data, header)
                {
                    details.play = Some(Arc::new(play));
                    details.shuffle = Some(Arc::new(shuffle));
                    details.playlist_shuffle = Some(shuffled);
                }
                let save_button = entries(&header["buttons"])
                    .filter_map(|button| button.get("toggleButtonRenderer"))
                    .find(|button| {
                        matches!(
                            button
                                .pointer("/defaultIcon/iconType")
                                .and_then(Value::as_str),
                            Some("BOOKMARK" | "BOOKMARK_BORDER")
                        )
                    });
                details.saved = details
                    .saved
                    .or_else(|| save_button.and_then(|button| button["isToggled"].as_bool()));
                details.playlist_id = details
                    .playlist_id
                    .or_else(|| {
                        details
                            .play
                            .as_ref()
                            .and_then(|target| target.playlist_id().map(str::to_owned))
                    })
                    .or_else(|| {
                        save_button
                            .and_then(|button| {
                                button.pointer(
                                    "/defaultServiceEndpoint/likeEndpoint/target/playlistId",
                                )
                            })
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    });
                details
            },
            thumbnail: thumbnail(&header["foregroundThumbnail"])
                .or_else(|| thumbnail(&header["thumbnail"])),
            wide_thumbnail: wide_thumbnail(&header["thumbnail"]),
            profile: profile_header.is_some(),
            banner: profile_header.and_then(|header| thumbnail(&header["thumbnail"])),
            artist: {
                let artist = text(&header["straplineTextOne"]);
                (!artist.is_empty()).then(|| {
                    entries(&header["straplineTextOne"]["runs"])
                        .find_map(|run| {
                            BrowseLink::from_endpoint(
                                &run["navigationEndpoint"]["browseEndpoint"],
                                artist.clone(),
                            )
                        })
                        .map_or(HeaderArtist::Text(artist), HeaderArtist::Link)
                })
            },
            artist_thumbnail: thumbnail(&header["straplineThumbnail"]),
            owner_link: header
                .pointer("/facepile/avatarStackViewModel/rendererContext/commandContext/onTap/innertubeCommand/browseEndpoint")
                .and_then(|endpoint| BrowseLink::from_endpoint(endpoint, owner.clone())),
            owner: owner.clone(),
            owner_thumbnail: header
                .pointer(
                    "/facepile/avatarStackViewModel/avatars/0/avatarViewModel/image/sources/0/url",
                )
                .and_then(Value::as_str)
                .filter(|url| url.starts_with("https://"))
                .map(str::to_owned),
            stats: text(&header["secondSubtitle"]),
            subtitle: ["subtitle", "monthlyListenerCount"]
                .into_iter()
                .map(|key| text(&header[key]))
                .filter(|part| !part.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" • "),
            shuffle: artist_action("playButton", "MUSIC_SHUFFLE"),
            mix: artist_action("startRadioButton", "MIX"),
            suggestions: None,
            related_playlists: None,
            subscribed,
            subscription_label: subscription_button
                .map(|button| {
                    text(
                        &button[if subscribed == Some(true) {
                            "subscribedButtonText"
                        } else {
                            "unsubscribedButtonText"
                        }],
                    )
                })
                .unwrap_or_default(),
            subscriber_count: subscription_button
                .and_then(|button| {
                    [
                        "shortSubscriberCountText",
                        "longSubscriberCountText",
                        "subscriberCountText",
                    ]
                    .into_iter()
                    .map(|key| text(&button[key]))
                    .find(|text| !text.trim().is_empty())
                })
                .unwrap_or_default(),
            about_views: artist_header
                .and(description_shelf)
                .map(|shelf| text(&shelf["subheader"]))
                .unwrap_or_default(),
            recommendations: artist_header
                .and_then(|header| ArtistRecommendations::from_menu(&header["menu"])),
            description_links: description_value.map(description_links).unwrap_or_default(),
        }),
        shelves,
        about,
        continuation,
        editable: editable_header.is_some(),
        description,
        privacy: edit_metadata
            .and_then(|v| v["privacy"].as_str())
            .filter(|privacy| matches!(*privacy, "PRIVATE" | "UNLISTED" | "PUBLIC"))
            .map(str::to_owned),
        library: library_filters(data),
        playlist_sort,
        podcast,
        ..Default::default()
    };
    if let Some((raw, header)) = header.zip(page.header.as_ref())
        && matches!(
            text(&raw["subtitle"]).split(" • ").next(),
            Some("Album" | "Single" | "EP")
        )
    {
        let (artist, artist_id) = match &header.artist {
            Some(HeaderArtist::Link(link)) => (Some(link.title.clone()), Some(link.id.clone())),
            Some(HeaderArtist::Text(name)) => (Some(name.clone()), None),
            None => (None, None),
        };
        AlbumMetadata {
            title: page.title.clone(),
            artist,
            artist_id,
            thumbnail: header.thumbnail.clone(),
        }
        .apply(&mut page);
    }
    Ok(page)
}

#[derive(Clone)]
pub(super) struct AlbumMetadata {
    title: String,
    artist: Option<String>,
    artist_id: Option<String>,
    thumbnail: Option<String>,
}

impl AlbumMetadata {
    pub(super) fn apply(&self, page: &mut Page) {
        for item in page.shelves.iter_mut().flat_map(|shelf| &mut shelf.items) {
            let Some(track) = item.track_mut() else {
                continue;
            };
            if track.details.episode.is_some() {
                continue;
            }
            let credits = track.details.credits.as_ref();
            let linked = credits.is_some_and(Credits::has_artist_link);
            let label = credits.map(Credits::artist_text).unwrap_or_default();
            // A row that names no artist shows its play count instead, even
            // when its menu's Go to artist links one. Compilations name some without a link.
            let named = linked
                || !label.is_empty()
                    && track.artist == label
                    && track.details.plays.as_deref() != Some(label.as_str());
            if !named && let Some(artist) = &self.artist {
                track.artist.clone_from(artist);
            }
            let other_artist = !linked && Some(&track.artist) != self.artist.as_ref();
            if track.details.artist_id.is_none() && !other_artist {
                track.details.artist_id.clone_from(&self.artist_id);
            }
            if track.album.is_none() {
                track.album = Some(self.title.clone());
            }
            if track.thumbnail.is_none() {
                track.thumbnail.clone_from(&self.thumbnail);
            }
        }
        if let Some(continuation) = &mut page.continuation {
            continuation.album = Some(self.clone());
        }
    }
}

/// Reads the chips and sort menu above a library page or its sorted reload.
fn library_filters(data: &Value) -> Option<LibraryFilters> {
    let list = data
        .pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer")
        .or_else(|| data.pointer("/continuationContents/sectionListContinuation"))?;
    let header = list.pointer("/header/musicSideAlignedItemRenderer")?;
    let chips = header["startItems"]
        .as_array()?
        .iter()
        .find_map(|item| item.pointer("/chipCloudRenderer/chips")?.as_array())?;
    // Chips wrap their browse in a command list beside a client-side persist command.
    fn browse(command: &Value) -> Option<&Value> {
        command.get("browseEndpoint").or_else(|| {
            command
                .pointer("/commandExecutorCommand/commands")?
                .as_array()?
                .iter()
                .find_map(|command| command.get("browseEndpoint"))
        })
    }
    let mut filters = LibraryFilters::default();
    for chip in chips
        .iter()
        .filter_map(|chip| chip.get("chipCloudChipRenderer"))
    {
        let selected = chip["isSelected"].as_bool().unwrap_or(false);
        let label = text(&chip["text"]);
        if label.trim().is_empty() {
            if chip.pointer("/icon/iconType").and_then(Value::as_str) == Some("CLOSE") {
                filters.clear = browse(&chip["navigationEndpoint"])
                    .and_then(|endpoint| BrowseLink::from_endpoint(endpoint, "Library".into()));
            }
            continue;
        }
        let command = &chip[if selected {
            "onDeselectedCommand"
        } else {
            "navigationEndpoint"
        }];
        if let Some(target) =
            browse(command).and_then(|endpoint| BrowseLink::from_endpoint(endpoint, label.clone()))
        {
            filters.chips.push(BrowseChoice {
                label,
                selected,
                target,
            });
        } else if let Some(token) = command
            .pointer(
                "/browseSectionListReloadEndpoint/continuation/reloadContinuationData/continuation",
            )
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
        {
            filters.reload_chips.push(SortChoice {
                label,
                selected,
                reload: Some(Continuation::new(token)),
            });
        }
    }
    if let Some(button) =
        entries(&header["endItems"]).find_map(|item| item.get("musicSortFilterButtonRenderer"))
    {
        let current = text(&button["title"]);
        for option in entries(&button["menu"]["musicMultiSelectMenuRenderer"]["options"])
            .filter_map(|option| option.get("musicMultiSelectMenuItemRenderer"))
        {
            let label = text(&option["title"]);
            let token = entries(&option["selectedCommand"]["commandExecutorCommand"]["commands"])
                .find_map(|command| {
                    command
                        .pointer("/browseSectionListReloadEndpoint/continuation/reloadContinuationData/continuation")?
                        .as_str()
                })
                .filter(|token| !token.is_empty());
            if let Some(token) = token
                && !label.trim().is_empty()
            {
                filters.sort.push(SortChoice {
                    selected: label == current,
                    label,
                    reload: Some(Continuation::new(token)),
                });
            }
        }
    }
    filters.empty = find(list, "messageRenderer").map(|message| {
        (
            text(&message["text"]),
            text(&message["subtext"]["messageSubtextRenderer"]["text"]),
        )
    });
    Some(filters)
}
