use super::*;
use crate::auth;
use anyhow::{Context, Result, ensure};
use std::{collections::HashSet, sync::Arc};

#[test]
#[ignore = "reads public artist, album and search display metadata without an account"]
fn live_public_visual_metadata() {
    let catalog = Catalog::new().unwrap();
    let artist = catalog
        .browse(&BrowseLink::new("UCRr1xG_2WIDs18a6cIiCxeA", "Daft Punk"))
        .unwrap();
    assert!(
        artist
            .tracks()
            .iter()
            .any(|track| track.details.plays.is_some())
    );
    let banner = artist.header.as_ref().unwrap().thumbnail.as_ref().unwrap();
    let bytes = reqwest::blocking::get(banner)
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .unwrap();
    let (width, height) = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .unwrap()
        .into_dimensions()
        .unwrap();
    assert!(
        width > 2 * height,
        "artist headers use the web's wide banner crop"
    );
    println!("artist_banner_pixels={width}x{height}");
    let album = catalog
        .browse(&BrowseLink::new(
            "MPREb_K8qWMWVqXGi",
            "Random Access Memories",
        ))
        .unwrap();
    let tracks = album.tracks();
    assert!(!tracks.is_empty());
    assert!(
        tracks
            .iter()
            .all(|track| track.thumbnail.is_some() && !track.artist.contains(" plays"))
    );
    println!(
        "album_tracks={} first_artist={} cover_present={}",
        tracks.len(),
        tracks[0].artist,
        tracks[0].thumbnail.is_some()
    );
    let header = album.header.unwrap();
    assert!(
        matches!(header.artist, Some(HeaderArtist::Link(artist)) if artist.id == "UCRr1xG_2WIDs18a6cIiCxeA")
    );
    assert!(header.subtitle.contains("Album"));
    assert!(!header.stats.is_empty());
    let search = catalog
        .search_filtered(
            "Daft Punk",
            crate::search::SearchFilter::All,
            crate::search::SearchScope::Catalog,
        )
        .unwrap();
    let featured = search
        .shelves
        .iter()
        .find(|shelf| shelf.layout == ShelfLayout::Featured)
        .expect("Public search must retain its featured result");
    assert!(
        matches!(featured.items.first(), Some(Item::Collection(collection)) if collection.id == "UCRr1xG_2WIDs18a6cIiCxeA")
    );
    assert!(
        featured
            .items
            .iter()
            .skip(1)
            .any(|item| matches!(item, Item::Track(_)))
    );
    println!("Public artist counts, album artist/stats and featured-search metadata passed");
}

#[test]
#[ignore = "uses the live YouTube Music service"]
fn live_catalog() {
    let api = Catalog::new().unwrap();
    let home = api.home().unwrap();
    assert!(!home.shelves.is_empty());
    let results = api
        .search_filtered(
            "Khruangbin",
            crate::search::SearchFilter::All,
            crate::search::SearchScope::Catalog,
        )
        .unwrap();
    assert!(!results.tracks().is_empty());
    let collection = home
        .shelves
        .iter()
        .flat_map(|s| &s.items)
        .find_map(|i| {
            if let Item::Collection(c) = i {
                Some(c)
            } else {
                None
            }
        })
        .unwrap();
    let page = api
        .browse(&BrowseLink::new(
            collection.id.clone(),
            collection.title.clone(),
        ))
        .unwrap();
    assert!(!page.tracks().is_empty());
    println!(
        "Home: {} shelves; search: {} tracks; {}: {} tracks",
        home.shelves.len(),
        results.tracks().len(),
        page.title,
        page.tracks().len()
    );
}

#[test]
#[ignore = "reads an explicitly selected owned playlist and refreshes Suggestions using the saved account; no account writes"]
fn live_owned_playlist_suggestions() -> Result<()> {
    let id = std::env::var("YT_MUSIC_LIVE_PLAYLIST")
        .context("Set YT_MUSIC_LIVE_PLAYLIST to an owned playlist")?;
    ensure!(id.starts_with("VLPL"), "Select a playlist browse ID");
    let operation = auth::Operation::default();
    let session = auth::Session::load(&operation)?
        .context("Sign in before running the Suggestions read check")?;
    let session = Arc::new(session);
    let mut catalog = Catalog::with_session(Some(session.clone()))?;
    let playlist = BrowseLink::new(&id, "Playlist");
    let page = match catalog.browse(&playlist) {
        Err(error) if auth::session_was_rejected(&error) => {
            let profile = session.source_profile.as_ref().context(
                "The saved session expired and has no browser profile. Reconnect in the app.",
            )?;
            let refreshed = profile.read_session(&operation)?;
            session.require_same_account(&refreshed)?;
            catalog = catalog.for_session(Some(Arc::new(refreshed)));
            catalog.browse(&playlist)?
        }
        result => result?,
    };
    ensure!(page.editable, "Select an owned editable playlist");
    let count = page.tracks().len();
    let seed = page
        .header
        .as_ref()
        .and_then(|header| header.suggestions.as_ref())
        .context("Playlist has no Suggestions seed")?;
    let batch = catalog.playlist_suggestions(seed, &id)?;
    ensure!(!batch.tracks.is_empty(), "Suggestions returned no rows");
    ensure!(
        batch.tracks.iter().all(|row| row.addable),
        "Suggestions returned an unusable Add action"
    );
    let reload = batch
        .reload
        .as_ref()
        .context("Suggestions returned no Refresh token")?;
    let next = catalog.playlist_suggestions(reload, &id)?;
    ensure!(!next.tracks.is_empty(), "Refresh returned no rows");
    ensure!(
        next.tracks.iter().all(|row| row.addable),
        "Refresh returned an unusable Add action"
    );
    ensure!(next.reload.is_some(), "Refresh returned no next token");
    ensure!(
        page.tracks().len() == count,
        "Suggestions changed playlist rows"
    );
    println!(
        "Suggestions rows={}, refreshed rows={}, playlist rows={count}, batch changed={}; read only",
        batch.tracks.len(),
        next.tracks.len(),
        !batch
            .tracks
            .iter()
            .map(|row| &row.track.id)
            .eq(next.tracks.iter().map(|row| &row.track.id)),
    );
    Ok(())
}

#[test]
#[ignore = "reads a public playlist and its continuation without an account"]
fn live_public_playlist_continuation() {
    let api = Catalog::new().unwrap();
    let first = api
        .browse(&BrowseLink::new(
            "VLPL_yH9Q5syvqggJSHEZsd4itCiA42Q6vJr",
            "LAS 1000 MEJORES CANCIONES DE LA HISTORIA",
        ))
        .unwrap();
    let second = api.more(first.continuation.as_ref().unwrap()).unwrap();
    assert!(!first.tracks().is_empty());
    assert!(!second.tracks().is_empty());
    assert!(second.continuation.is_some());
    println!(
        "Playlist: {} initial tracks, {} continued tracks with another page",
        first.tracks().len(),
        second.tracks().len()
    );
}

#[test]
#[ignore = "reads a public podcast episode description with issued chapter links"]
fn live_public_episode_chapters() {
    let catalog = Catalog::new().unwrap();
    let page = catalog
        .browse(&BrowseLink::new("MPEDK5LhnIlxN4g", "Episode"))
        .unwrap();
    let track = page.tracks().pop().unwrap();
    let chapters = &track.details.episode.as_ref().unwrap().chapters;
    assert_eq!(track.id, "K5LhnIlxN4g");
    assert!(chapters.len() >= 2);
    assert_eq!(chapters[0].start_seconds, 0);
    assert!(chapters.iter().all(|chapter| !chapter.title.is_empty()));
    let starts: Vec<_> = chapters
        .iter()
        .map(|chapter| chapter.start_seconds)
        .collect();
    assert_eq!(starts.iter().collect::<HashSet<_>>().len(), starts.len());
    println!("Public episode chapter offsets: {starts:?}");
}

#[test]
#[ignore = "uses public YouTube Music discovery pages without an account"]
fn live_public_discovery_navigation() {
    let catalog = Catalog::new().unwrap();
    let explore = catalog.explore().unwrap();
    let links: Vec<_> = explore
        .shelves
        .iter()
        .flat_map(|shelf| &shelf.items)
        .filter_map(|item| {
            if let Item::Navigation(link) = item {
                Some(link)
            } else {
                None
            }
        })
        .collect();
    for id in [
        "FEmusic_new_releases",
        "FEmusic_charts",
        "FEmusic_moods_and_genres",
    ] {
        let link = links
            .iter()
            .find(|link| link.id == id)
            .expect("Explore must expose the destination");
        let page = catalog.browse(link).unwrap();
        if id != "FEmusic_moods_and_genres" {
            assert!(
                page.shelves
                    .iter()
                    .flat_map(|shelf| &shelf.items)
                    .any(|item| matches!(item, Item::Track(_) | Item::Collection(_)))
            );
            println!("{}: {} shelves", link.title, page.shelves.len());
            continue;
        }
        let category = page
            .shelves
            .iter()
            .flat_map(|shelf| &shelf.items)
            .find_map(|item| {
                if let Item::Navigation(link) = item {
                    (link.id == "FEmusic_moods_and_genres_category" && link.params.is_some())
                        .then_some(link)
                } else {
                    None
                }
            })
            .expect("Moods must expose a category with its own parameters");
        let playlists = catalog.browse(category).unwrap();
        assert!(
            playlists
                .shelves
                .iter()
                .flat_map(|shelf| &shelf.items)
                .any(|item| matches!(item, Item::Collection(_)))
        );
        println!(
            "{}: {} category shelves; {}: {} playlist shelves",
            link.title,
            page.shelves.len(),
            category.title,
            playlists.shelves.len()
        );
    }
}

#[test]
#[ignore = "uses two public Home continuation reads without an account"]
fn live_public_home_continuation() {
    let catalog = Catalog::new().unwrap();
    let mut page = catalog.home().unwrap();
    assert!(!page.shelves.is_empty());
    for _ in 0..2 {
        page = catalog
            .more(page.continuation.as_ref().expect("Home must paginate"))
            .unwrap();
        assert!(
            !page.shelves.is_empty(),
            "Home continuation must contain shelves"
        );
        assert!(page.shelves.iter().all(|shelf| !shelf.items.is_empty()));
    }
}

#[test]
#[ignore = "uses public Home filter and Charts country reads without an account"]
fn live_public_browse_filters() {
    let catalog = Catalog::new().unwrap();
    let home = catalog.home().unwrap();
    assert!(home.chips.iter().all(|choice| !choice.selected));
    let relax = &home
        .chips
        .iter()
        .find(|choice| choice.label == "Relax")
        .expect("Home must expose Relax")
        .target;
    let filtered = catalog.browse(relax).unwrap();
    assert!(
        filtered
            .chips
            .iter()
            .any(|choice| choice.label == "Relax" && choice.selected)
    );
    assert_eq!(filtered.chips.len(), home.chips.len());
    let deselect = &filtered
        .chips
        .iter()
        .find(|choice| choice.label == "Relax" && choice.selected)
        .unwrap()
        .target;
    let reset = catalog.browse(deselect).unwrap();
    assert!(reset.chips.iter().all(|choice| !choice.selected));
    assert_eq!(reset.title, "Home");

    let explore = catalog.explore().unwrap();
    let charts = explore
        .shelves
        .iter()
        .flat_map(|shelf| &shelf.items)
        .find_map(|item| {
            if let Item::Navigation(link) = item {
                (link.id == "FEmusic_charts").then_some(link)
            } else {
                None
            }
        })
        .expect("Explore must expose Charts");
    let countries = catalog.browse(charts).unwrap();
    for label in ["Canada", "United Kingdom", "Global"] {
        let target = &countries
            .countries
            .iter()
            .find(|choice| choice.label == label)
            .expect("Charts must expose the country")
            .target;
        let selected = catalog.browse(target).unwrap();
        assert_eq!(selected.title, "Charts");
        assert_eq!(selected.countries.len(), countries.countries.len());
        assert!(
            selected.countries.iter().any(
                |choice| choice.selected && choice.target.chart_country == target.chart_country
            )
        );
        assert!(!selected.shelves.is_empty());
        println!(
            "{label}: service-confirmed selection, {} country choices",
            selected.countries.len()
        );
    }
    println!(
        "Home: {} chips; select and reset confirmed",
        home.chips.len()
    );
}
