use super::{
    credits::{self, CreditRun, Credits},
    json::{
        duration, entries, find, listed_thumbnail, run_browse_id, single_spaced, text, thumbnail,
        valid_artist_id, valid_video_id,
    },
    podcast::episode_context,
    types::{
        ArtistSubscription, BrowseLink, CardAction, CardControls, ChartRank, Collection,
        CollectionDetails, Continuation, Dismissal, Item, PlaylistTarget, Rating, Shelf,
        ShelfLayout, ShelfMore, ShelfThumbnail, Track, TrackDetails, WatchTarget,
    },
};
use serde_json::Value;
use std::sync::Arc;

fn flex_columns(row: &Value) -> impl Iterator<Item = Option<&Value>> {
    entries(&row["flexColumns"])
        .map(|column| column.pointer("/musicResponsiveListItemFlexColumnRenderer/text"))
}

pub(crate) fn parse_item(value: &Value) -> Option<Item> {
    if let Some(button) = value.get("musicNavigationButtonRenderer") {
        let endpoint = button.pointer("/clickCommand/browseEndpoint")?;
        let mut link = BrowseLink::from_endpoint(endpoint, text(&button["buttonText"]))?;
        link.accent = button
            .pointer("/solid/leftStripeColor")
            .and_then(Value::as_u64)
            .map(|argb| (argb & 0xff_ffff) as u32);
        return Some(Item::from(link));
    }
    let row = value
        .get("musicResponsiveListItemRenderer")
        .or_else(|| value.get("musicTwoRowItemRenderer"))
        .or_else(|| value.get("musicCardShelfRenderer"))
        .or_else(|| value.get("musicMultiRowListItemRenderer"))?;
    let mut columns = flex_columns(row);
    let title_value = columns.next().flatten().unwrap_or(&row["title"]);
    let title = text(title_value);
    if title.is_empty() {
        return None;
    }
    let endpoint = entries(&title_value["runs"])
        .next()
        .and_then(|run| run.get("navigationEndpoint"))
        .or_else(|| row.get("navigationEndpoint"));
    let video_id = row.pointer("/playlistItemData/videoId").and_then(Value::as_str)
        .or_else(|| endpoint?.pointer("/watchEndpoint/videoId")?.as_str())
        .or_else(|| row.pointer("/onTap/watchEndpoint/videoId")?.as_str())
        .or_else(|| row.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId")?.as_str());
    let mut metadata: Vec<_> = columns.flatten().collect();
    let column_count = metadata.len();
    metadata.extend([&row["subtitle"], &row["secondTitle"]]);
    metadata.extend(
        entries(&row["fixedColumns"])
            .filter_map(|v| v.pointer("/musicResponsiveListItemFixedColumnRenderer/text")),
    );
    if let Some(id) = video_id.filter(|id| valid_video_id(id)) {
        let runs: Vec<&Value> = metadata.iter().flat_map(|v| entries(&v["runs"])).collect();
        let mut episode = episode_context(row, id, &runs).ok()?;
        if let Some(episode) = &mut episode {
            episode.page_link = endpoint
                .and_then(|endpoint| endpoint.get("browseEndpoint"))
                .and_then(|endpoint| BrowseLink::from_endpoint(endpoint, title.clone()))
                .filter(|link| link.id.strip_prefix("MPED") == Some(id));
        }
        let visible = &metadata[..column_count.max(1)];
        let credits = Credits::parse(visible, false);
        let artist = if let Some(episode) = &episode {
            episode
                .show_id
                .as_deref()
                .and_then(|id| {
                    runs.iter()
                        .filter(|run| run_browse_id(run) == Some(id))
                        .find_map(|run| run["text"].as_str())
                })
                .unwrap_or("Podcast")
                .to_owned()
        } else if credits.has_artist_link() {
            credits.artist_text()
        } else {
            // A secondary field can name the artist for menus and queue labels
            // without giving a plain occurrence in the visible row a destination.
            let secondary = Credits::parse(&metadata[visible.len()..], false);
            if secondary.has_artist_link() {
                secondary.artist_text()
            } else {
                Some(credits.artist_text())
                    .filter(|artist| !artist.is_empty() && duration(artist).is_none())
                    .or_else(|| {
                        metadata.iter().map(|v| text(v)).find(|s| {
                            !s.is_empty()
                                && !s.starts_with("Song")
                                && !s.starts_with("Video")
                                && duration(s).is_none()
                        })
                    })
                    .unwrap_or_else(|| "YouTube Music".into())
            }
        };
        // A duration is never a link, but an album such as JAY-Z's "4:44" can look like one.
        let linked = |run: &Value| run.get("navigationEndpoint").is_some();
        let duration = runs
            .iter()
            .filter(|r| !linked(r))
            .find_map(|r| r["text"].as_str().and_then(duration))
            .or_else(|| {
                metadata
                    .iter()
                    .filter(|value| !entries(&value["runs"]).any(linked))
                    .find_map(|value| duration(&text(value)))
            })
            .or_else(|| duration(&text(&row["lengthText"])))
            .or_else(|| {
                episode
                    .as_ref()
                    .and_then(|episode| duration(&episode.duration_text))
            });
        let mut details = track_details(row, &runs, id, Some(credits));
        if column_count > 1 {
            let columns: Vec<_> = visible
                .iter()
                .map(|column| credits::column_runs(column))
                .filter(|runs| !runs.is_empty())
                .collect();
            if columns.len() > 1 {
                details.byline_columns = Some(columns.into_boxed_slice());
            }
        }
        details.episode = episode;
        details.explicit = explicit(row);
        details.live = live(row);
        let (thumb, wide) = thumbnail_info(row);
        details.wide_thumbnail = wide;
        details.rank = ChartRank::from_row(row);
        details.unavailable =
            row["musicItemRendererDisplayPolicy"] == "MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT";
        return Some(Item::from(Track {
            id: id.to_owned(),
            title,
            artist,
            album: details.album_link().map(|link| link.title.clone()),
            duration,
            thumbnail: thumb,
            details,
        }));
    }
    let id = endpoint?.pointer("/browseEndpoint/browseId")?.as_str()?;
    let mut details = collection_details(row, id);
    let (thumbnail, wide) = thumbnail_info(row.get("thumbnailRenderer").unwrap_or(row));
    details.wide_thumbnail = wide;
    let subtitle = metadata.into_iter().find_map(|value| {
        let label = text(value);
        (!label.is_empty()).then_some((value, label))
    });
    if let Some((value, _)) = &subtitle
        && !value["simpleText"].is_string()
    {
        details.subtitle_runs = entries(&value["runs"])
            .filter_map(|run| {
                let label = single_spaced(run["text"].as_str()?);
                let link = run
                    .pointer("/navigationEndpoint/browseEndpoint")
                    .and_then(|endpoint| BrowseLink::from_endpoint(endpoint, label.clone()));
                Some(link.map_or(CreditRun::Plain(label), CreditRun::Link))
            })
            .collect();
        if details.subtitle_runs.iter().all(|run| run.link().is_none()) {
            details.subtitle_runs.clear();
        }
    }
    Some(Item::from(Collection {
        id: id.to_owned(),
        title,
        subtitle: subtitle.map(|(_, label)| label).unwrap_or_default(),
        thumbnail,
        details,
    }))
}

pub(crate) fn explicit(row: &Value) -> bool {
    ["badges", "subtitleBadges", "subtitleBadge"]
        .into_iter()
        .filter_map(|key| row[key].as_array())
        .flatten()
        .any(|badge| {
            badge
                .pointer("/musicInlineBadgeRenderer/icon/iconType")
                .and_then(Value::as_str)
                == Some("MUSIC_EXPLICIT_BADGE")
        })
}

/// Rows in Up next name the badge differently from rows on a page.
pub(crate) fn live(row: &Value) -> bool {
    entries(&row["badges"])
        .chain(entries(&row["subtitleBadge"]))
        .any(|badge| badge.get("liveBadgeRenderer").is_some() || badge.get("liveBadge").is_some())
}

fn pinned(row: &Value) -> bool {
    let inline = ["badges", "subtitleBadges", "subtitleBadge"]
        .into_iter()
        .filter_map(|key| row[key].as_array())
        .flatten()
        .any(|badge| {
            matches!(
                badge
                    .pointer("/musicInlineBadgeRenderer/icon/iconType")
                    .and_then(Value::as_str),
                Some("KEEP" | "KEEP_FILLED")
            )
        });
    inline
        || entries(&row["additionalIcons"])
            .any(|icon| matches!(icon["iconType"].as_str(), Some("KEEP" | "KEEP_FILLED")))
}

fn thumbnail_info(row: &Value) -> (Option<String>, bool) {
    let Some(thumbnails) = find(row, "thumbnails") else {
        return (None, false);
    };
    (listed_thumbnail(thumbnails), listed_wide(thumbnails))
}

pub(crate) fn wide_thumbnail(row: &Value) -> bool {
    find(row, "thumbnails").is_some_and(listed_wide)
}

fn listed_wide(thumbnails: &Value) -> bool {
    entries(thumbnails).last().is_some_and(|thumbnail| {
        let width = thumbnail["width"].as_u64().unwrap_or(0);
        let height = thumbnail["height"].as_u64().unwrap_or(0);
        height > 0 && width * 10 > height * 13
    })
}

fn item_rating(row: &Value) -> Option<Rating> {
    let menu = row.pointer("/menu/menuRenderer")?;
    if let Some(rating) = entries(&menu["topLevelButtons"])
        .find_map(|button| {
            button
                .pointer("/likeButtonRenderer/likeStatus")
                .and_then(Value::as_str)
        })
        .and_then(|status| match status {
            "LIKE" => Some(Rating::Like),
            "DISLIKE" => Some(Rating::Dislike),
            "INDIFFERENT" => Some(Rating::Indifferent),
            _ => None,
        })
    {
        return Some(rating);
    }
    menu["items"]
        .as_array()?
        .iter()
        .filter_map(|item| item.get("toggleMenuServiceItemRenderer"))
        .find_map(|toggle| {
            let status = toggle
                .pointer("/defaultServiceEndpoint/likeEndpoint/status")?
                .as_str()?;
            match status {
                "LIKE" if toggle["isToggled"] == true => Some(Rating::Like),
                "LIKE" => Some(Rating::Indifferent),
                "INDIFFERENT" => Some(Rating::Like),
                _ => None,
            }
        })
}

pub(super) fn collection_details(row: &Value, browse_id: &str) -> CollectionDetails {
    let menu = &row["menu"]["menuRenderer"];
    let playlist_id = browse_id.strip_prefix("VL").or_else(|| {
        entries(&menu["items"])
            .filter_map(|item| item.get("toggleMenuServiceItemRenderer"))
            .find_map(|toggle| {
                toggle
                    .pointer("/defaultServiceEndpoint/likeEndpoint/target/playlistId")?
                    .as_str()
            })
    });
    let subscribed = if browse_id.starts_with("UC") {
        row.pointer("/subscriptionButton/subscribeButtonRenderer")
            .into_iter()
            .chain(
                entries(&menu["topLevelButtons"])
                    .filter_map(|button| button.get("subscribeButtonRenderer")),
            )
            .find_map(|button| ArtistSubscription::from_button(button).ok())
            .map(|subscription| subscription.subscribed)
    } else {
        None
    };
    let upcoming = upcoming(row);
    CollectionDetails {
        upcoming,
        dismissals: Dismissal::from_menu(&row["menu"]),
        play: row.pointer("/thumbnailOverlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint")
            .or_else(|| row.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint"))
            .or_else(|| find(&row["buttons"], "musicPlayButtonRenderer").and_then(|button| button.get("playNavigationEndpoint")))
            .and_then(PlaylistTarget::from_navigation)
            .or_else(|| card_action(row, "PLAY_ARROW"))
            .filter(|_| !upcoming)
            .map(Arc::new),
        shuffle: collection_action(row, "MUSIC_SHUFFLE")
            .or_else(|| card_action(row, "MUSIC_SHUFFLE").map(Arc::new)),
        playlist_shuffle: None,
        mix: collection_action(row, "MIX").or_else(|| card_action(row, "MIX").map(Arc::new)),
        playlist_id: playlist_id.map(str::to_owned),
        saved: subscribed.or_else(|| item_rating(row).map(|rating| rating == Rating::Like)),
        explicit: explicit(row),
        pinned: pinned(row),
        new_release: entries(&row["badges"]).any(|badge| {
            badge.pointer("/textBadgeRenderer/label/runs/0/text").and_then(Value::as_str)
                == Some("NEW")
        }),
        wide_thumbnail: false,
        rank: ChartRank::from_row(row),
        subtitle_runs: Vec::new(),
        thumbnail_corner: row.pointer("/thumbnailCornerOverlay/musicThumbnailRenderer").and_then(|overlay| {
            let title = overlay.pointer("/accessibilityData/accessibilityData/label")?.as_str()?;
            let owner = BrowseLink::from_endpoint(overlay.pointer("/onTap/browseEndpoint")?, title.to_owned())?;
            Some(Arc::new((thumbnail(&overlay["thumbnail"])?, owner)))
        }),
        editable: browse_id.strip_prefix("VL").filter(|id| !id.is_empty()).is_some_and(|id| {
            entries(&menu["items"])
                .any(|item| {
                    item.pointer("/menuNavigationItemRenderer/navigationEndpoint/playlistEditorEndpoint/playlistId")
                        .and_then(Value::as_str) == Some(id)
                })
        }),
        card: CardControls {
            actions: entries(&row["buttons"])
                .filter_map(|button| {
                    match button.pointer("/buttonRenderer/icon/iconType")?.as_str()? {
                        "PLAY_ARROW" => Some(CardAction::Play),
                        "MUSIC_SHUFFLE" => Some(CardAction::Shuffle),
                        "MIX" => Some(CardAction::Mix),
                        _ => None,
                    }
                })
                .collect(),
            chevron: row.get("endIcon").is_some(),
        },
    }
}

/// Whether a card's badge or a page header's countdown says an album isn't out yet.
fn upcoming(row: &Value) -> bool {
    row["countdownTimer"].is_object()
        || entries(&row["thumbnailOverlays"]).any(|overlay| {
            overlay
                .pointer("/overlay/thumbnailBadgeViewModel/text")
                .and_then(Value::as_str)
                == Some("Coming soon")
        })
}

/// The Play, Shuffle or Mix button of a top search result or a page's header.
fn card_action(row: &Value, icon: &str) -> Option<PlaylistTarget> {
    row["buttons"]
        .as_array()?
        .iter()
        .filter_map(|button| button.get("buttonRenderer"))
        .find(|button| button.pointer("/icon/iconType").and_then(Value::as_str) == Some(icon))
        .and_then(|button| {
            ["command", "navigationEndpoint"]
                .into_iter()
                .find_map(|key| PlaylistTarget::from_navigation(&button[key]))
        })
}

fn collection_action(row: &Value, icon: &str) -> Option<Arc<PlaylistTarget>> {
    let menu = row
        .pointer("/menu/menuRenderer")
        .or_else(|| find(&row["buttons"], "menuRenderer"))?;
    menu["items"]
        .as_array()?
        .iter()
        .filter_map(|item| item.get("menuNavigationItemRenderer"))
        .find(|item| item.pointer("/icon/iconType").and_then(Value::as_str) == Some(icon))
        .and_then(|item| PlaylistTarget::from_navigation(&item["navigationEndpoint"]))
        .map(Arc::new)
}

pub(crate) fn track_details(
    row: &Value,
    runs: &[&Value],
    video_id: &str,
    credits: Option<Credits>,
) -> TrackDetails {
    let byline_ids = runs.iter().filter_map(|run| run_browse_id(run));
    let watch = WatchTarget::from_row(row, video_id);
    let mut details = TrackDetails {
        plays: flex_columns(row)
            .skip(1)
            .flatten()
            .map(text)
            .find(|label| {
                label.starts_with(|c: char| c.is_ascii_digit())
                    && (label.ends_with(" plays") || label.ends_with(" views"))
            })
            .or_else(|| {
                ["viewCountText", "shortViewCountText"]
                    .into_iter()
                    .map(|key| text(&row[key]))
                    .find(|label| !label.is_empty())
            }),
        dismissals: Dismissal::from_menu(&row["menu"]),
        video: watch.as_ref().is_some_and(WatchTarget::is_video),
        watch: watch.map(Arc::new),
        rating: item_rating(row),
        resume_seconds: crate::listening::account_progress(row),
        set_video_id: row
            .pointer("/playlistItemData/playlistSetVideoId")
            .and_then(Value::as_str)
            .or_else(|| row["playlistItemData"]["setVideoId"].as_str())
            .map(str::to_owned),
        artist_id: byline_ids
            .clone()
            .find(|id| valid_artist_id(id))
            .map(str::to_owned),
        album_id: byline_ids
            .clone()
            .find(|id| id.starts_with("MPRE"))
            .map(str::to_owned),
        year: runs
            .iter()
            .filter(|run| run.get("navigationEndpoint").is_none())
            .filter_map(|run| run["text"].as_str())
            .find(|text| text.len() == 4 && text.bytes().all(|byte| byte.is_ascii_digit()))
            .map(str::to_owned),
        ..Default::default()
    };
    details.links = runs
        .iter()
        .filter_map(|run| credits::run_link(run))
        .collect();
    if let Some(credits) = credits {
        let text: String = credits.visible().map(CreditRun::label).collect();
        details.byline = (!text.is_empty()).then_some(text);
        details.credits = Some(credits);
    }
    for item in entries(&row["menu"]["menuRenderer"]["items"]) {
        let navigation = &item["menuNavigationItemRenderer"];
        let endpoint = &navigation["navigationEndpoint"]["browseEndpoint"];
        let menu_browse_id = endpoint["browseId"].as_str();
        if let Some(id) = menu_browse_id.filter(|id| id.starts_with("MPTC")) {
            details.credits_id = Some(id.to_owned());
        }
        // Search rows name the album only in their menu's Go to album.
        if details.album_id.is_none()
            && let Some(id) = menu_browse_id.filter(|id| id.starts_with("MPRE"))
        {
            details.album_id = Some(id.to_owned());
        }
        if details.artist_id.is_none()
            && navigation["icon"]["iconType"] == "ARTIST"
            && let Some(artist) = BrowseLink::from_endpoint(endpoint, text(&navigation["text"]))
            && valid_artist_id(&artist.id)
        {
            details.artist_id = Some(artist.id);
        }
        let Some(menu) = item
            .get("toggleMenuServiceItemRenderer")
            .or_else(|| item.get("menuServiceItemRenderer"))
        else {
            continue;
        };
        let icon = menu
            .pointer("/defaultIcon/iconType")
            .or_else(|| menu.pointer("/icon/iconType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let token = |key: &str| {
            menu.get(key)
                .and_then(|v| v.pointer("/feedbackEndpoint/feedbackToken"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        if let Some(action) = menu
            .pointer("/serviceEndpoint/playlistEditEndpoint/actions")
            .and_then(Value::as_array)
            .and_then(|actions| {
                actions
                    .iter()
                    .find(|action| action["action"] == "ACTION_REMOVE_VIDEO")
            })
        {
            details.set_video_id = action["setVideoId"].as_str().map(str::to_owned);
        }
        match icon {
            "BOOKMARK_BORDER" => {
                details.in_library = Some(menu["isToggled"].as_bool().unwrap_or(false));
                details.add_library = token("defaultServiceEndpoint");
                details.remove_library = token("toggledServiceEndpoint");
            }
            "BOOKMARK" => {
                details.in_library = Some(true);
                details.add_library = token("toggledServiceEndpoint");
                details.remove_library = token("defaultServiceEndpoint");
            }
            "REMOVE_FROM_HISTORY" => details.remove_history = token("serviceEndpoint"),
            _ => {}
        }
    }
    details
}

fn parse_shelf(wrapper: &Value, kind: &str, shelf: &Value) -> Option<Shelf> {
    let contents = shelf.get("contents").unwrap_or(&shelf["items"]);
    let contents = contents.as_array().map(Vec::as_slice).unwrap_or_default();
    let carousel = &shelf["header"]["musicCarouselShelfBasicHeaderRenderer"];
    let mut items = Vec::new();
    if kind == "musicCardShelfRenderer" {
        items.extend(parse_item(wrapper));
    }
    items.extend(contents.iter().filter_map(parse_item));
    if items.is_empty() {
        return None;
    }
    let title = match kind {
        "musicCarouselShelfRenderer" => text(&carousel["title"]),
        "gridRenderer" => text(&shelf["header"]["gridHeaderRenderer"]["title"]),
        "musicCardShelfRenderer" => {
            let card_title = text(&shelf["title"]);
            for item in &mut items {
                if let Item::Track(track) = item
                    && (track.artist == "YouTube Music" || track.artist.ends_with(" plays"))
                {
                    Arc::make_mut(track).artist.clone_from(&card_title);
                }
            }
            // The card names its related songs in a message above the rows.
            contents
                .iter()
                .find_map(|item| item.pointer("/messageRenderer/text"))
                .map(text)
                .unwrap_or_default()
        }
        _ => text(&shelf["title"]),
    };
    let layout = match kind {
        "musicCardShelfRenderer" => ShelfLayout::Featured,
        _ => match shelf_layout(contents) {
            ShelfLayout::Cards if shelf["itemSize"] == "COLLECTION_STYLE_ITEM_SIZE_SMALL" => {
                ShelfLayout::SmallCards
            }
            ShelfLayout::Cards if matches!(kind, "gridRenderer" | "musicGridRenderer") => {
                ShelfLayout::Grid
            }
            layout => layout,
        },
    };
    let more = BrowseLink::from_endpoint(
        &shelf["bottomEndpoint"]["browseEndpoint"],
        text(&shelf["bottomText"]),
    )
    .map(ShelfMore::Browse)
    .or_else(|| {
        let button = carousel.pointer("/moreContentButton/buttonRenderer")?;
        let title = text(&button["text"]);
        let endpoint = &button["navigationEndpoint"];
        let Some(watch) = endpoint.get("watchEndpoint") else {
            return BrowseLink::from_endpoint(&endpoint["browseEndpoint"], title)
                .map(ShelfMore::Browse);
        };
        // Play all starts from one of the shelf's own songs.
        let watch = WatchTarget::from_endpoint(watch)?;
        let first = watch.video_id()?;
        let playable = items
            .iter()
            .any(|item| item.playable_track().is_some_and(|track| track.id == first));
        (playable && !title.is_empty()).then(|| ShelfMore::Play {
            title,
            watch: Arc::new(watch),
        })
    });
    let header_thumbnail = carousel
        .pointer("/thumbnail/musicThumbnailRenderer")
        .and_then(|renderer| {
            let url = thumbnail(renderer)?;
            let circle = renderer["thumbnailCrop"].as_str() == Some("MUSIC_THUMBNAIL_CROP_CIRCLE")
                || url.contains("googleusercontent.com/a/");
            Some(ShelfThumbnail { url, circle })
        });
    let link = carousel
        .pointer("/title/runs/0/navigationEndpoint/browseEndpoint")
        .and_then(|endpoint| BrowseLink::from_endpoint(endpoint, title.clone()));
    Some(Shelf {
        title,
        link,
        thumbnail: header_thumbnail,
        items,
        layout,
        rows_per_column: shelf["numItemsPerColumn"]
            .as_str()
            .and_then(|rows| rows.parse().ok()),
        more,
        strapline: text(&carousel["strapline"]).to_uppercase(),
    })
}

pub(super) fn parse_shelves(value: &Value, shelves: &mut Vec<Shelf>) {
    match value {
        Value::Object(map) => {
            for key in [
                "musicCarouselShelfRenderer",
                "musicShelfRenderer",
                "musicPlaylistShelfRenderer",
                "musicCardShelfRenderer",
                "itemSectionRenderer",
                "musicPlaylistShelfContinuation",
                "musicShelfContinuation",
                "musicGridRenderer",
                "gridRenderer",
            ] {
                if let Some(shelf) = map.get(key) {
                    shelves.extend(parse_shelf(value, key, shelf));
                    return;
                }
            }
            if let Some(invitation) = map.get("musicTastebuilderShelfRenderer") {
                shelves.extend(taste_builder(invitation));
                return;
            }
            for child in map.values() {
                parse_shelves(child, shelves);
            }
        }
        Value::Array(items) => {
            let mut rows = Vec::new();
            let mut start = 0;
            let flush = |shelves: &mut Vec<Shelf>, rows: &mut Vec<Item>, contents: &[Value]| {
                if !rows.is_empty() {
                    shelves.push(Shelf {
                        items: std::mem::take(rows),
                        layout: shelf_layout(contents),
                        ..Default::default()
                    });
                }
            };
            for (index, item) in items.iter().enumerate() {
                if item.get("musicCardShelfRenderer").is_none()
                    && let Some(row) = parse_item(item)
                {
                    rows.push(row);
                    continue;
                }
                flush(shelves, &mut rows, &items[start..index]);
                parse_shelves(item, shelves);
                start = index + 1;
            }
            flush(shelves, &mut rows, &items[start..]);
        }
        _ => {}
    }
}

/// Only a guest's, whose button asks them to sign in. The app has no artist picker for an account.
fn taste_builder(shelf: &Value) -> Option<Shelf> {
    shelf.pointer("/actionButton/buttonRenderer/navigationEndpoint/modalEndpoint/modal/modalWithTitleAndButtonRenderer/button/buttonRenderer/navigationEndpoint/signInEndpoint")?;
    let title = text(&shelf["primaryText"]);
    let sizes = shelf
        .pointer("/thumbnail/musicTastebuilderShelfThumbnailRenderer/thumbnail/thumbnails")?
        .as_array()?;
    let url = sizes.last()?["url"].as_str()?.to_owned();
    (!title.is_empty()).then(|| Shelf {
        title,
        strapline: text(&shelf["secondaryText"]),
        thumbnail: Some(ShelfThumbnail { url, circle: false }),
        layout: ShelfLayout::TasteBuilder,
        ..Default::default()
    })
}

fn shelf_layout(items: &[Value]) -> ShelfLayout {
    let mut two_row = items
        .iter()
        .filter_map(|item| item.get("musicTwoRowItemRenderer"));
    if let Some(first) = two_row.next()
        && std::iter::once(first).chain(two_row).all(|item| {
            item["aspectRatio"].as_str()
                == Some("MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_RECTANGLE_16_9")
        })
    {
        return ShelfLayout::Videos;
    }
    if items
        .iter()
        .any(|item| item.get("musicMultiRowListItemRenderer").is_some())
    {
        return ShelfLayout::Episodes;
    }
    if items
        .iter()
        .any(|item| item.get("musicResponsiveListItemRenderer").is_some())
    {
        return ShelfLayout::Songs;
    }
    ShelfLayout::Cards
}

pub(super) fn owned_continuation(owner: &Value) -> Option<Continuation> {
    entries(&owner["continuations"])
        .find_map(|entry| {
            entry
                .pointer("/nextContinuationData/continuation")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            owner["contents"].as_array()?.iter().find_map(|entry| {
                entry
                    .pointer(
                        "/continuationItemRenderer/continuationEndpoint/continuationCommand/token",
                    )
                    .and_then(Value::as_str)
            })
        })
        .filter(|token| !token.is_empty())
        .map(Continuation::new)
}
