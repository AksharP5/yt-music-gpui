use super::*;
use crate::catalog::{
    browse::parse_browse_page,
    client::{
        CLIENT_VERSION, MAX_RESPONSE_BYTES, PLAYER_ENDPOINT, Replies, SUGGESTIONS_ENDPOINT,
        answers, collect_collection_tracks, local_timezone, remember_guest_visitor, send_read,
    },
};
use anyhow::ensure;
use serde_json::{Value, json};
use std::{io::Read, sync::Arc, time::Duration};

#[test]
fn catalog_response_stops_reading_at_its_size_limit() {
    let data = br#"{"contents":[]}"#;
    assert_eq!(
        read_response(data.as_slice()).unwrap(),
        json!({"contents": []})
    );

    let mut padding = std::io::repeat(b' ').take(MAX_RESPONSE_BYTES * 2);
    let response = data.as_slice().chain(&mut padding);
    let error = read_response(response).unwrap_err();
    assert_eq!(
        error.to_string(),
        "YouTube Music returned an oversized response"
    );
    assert_eq!(padding.limit(), MAX_RESPONSE_BYTES + data.len() as u64 - 1);
}

#[test]
fn collection_tracks_reaches_songs_after_an_empty_page() {
    let tracks = collect_collection_tracks(
        playlist_page(&["first"], true),
        || true,
        |next| {
            Ok(match next.token() {
                "tail" => Page {
                    continuation: Some(Continuation::new("after-empty-page")),
                    ..Default::default()
                },
                "after-empty-page" => playlist_page(&["last"], false),
                token => panic!("Unexpected page cursor {token}"),
            })
        },
    )
    .unwrap();

    assert_eq!(
        tracks
            .iter()
            .filter_map(|track| track.details.set_video_id.as_deref())
            .collect::<Vec<_>>(),
        ["first", "last"]
    );
}

#[test]
fn an_empty_browse_continuation_keeps_the_loaded_playlist() {
    let end = json!({"responseContext": {}, "trackingParams": "tracking"});
    let tracks = collect_collection_tracks(
        playlist_page(&["first"], true),
        || true,
        |_| parse_browse_page(&end, "More music", true),
    )
    .unwrap();

    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].details.set_video_id.as_deref(), Some("first"));
    assert!(parse_page(&end, "Playlist").is_err());
}

#[test]
fn collection_tracks_stop_requesting_pages_after_sign_out() {
    let signed_in = std::cell::Cell::new(true);
    let mut calls = 0;
    let error = collect_collection_tracks(
        playlist_page(&["first"], true),
        || signed_in.get(),
        |_| {
            calls += 1;
            signed_in.set(false);
            Ok(playlist_page(&["second"], true))
        },
    )
    .unwrap_err();

    assert_eq!(calls, 1);
    assert!(error.to_string().contains("Signed out"));
}

#[test]
fn collection_tracks_errors_when_a_page_repeats_its_cursor() {
    let mut calls = 0;
    let error = collect_collection_tracks(
        playlist_page(&["first"], true),
        || true,
        |_| {
            calls += 1;
            ensure!(calls == 1, "Request repeated");
            Ok(playlist_page(&["second"], true))
        },
    )
    .unwrap_err();

    assert_eq!(calls, 1);
    assert!(error.to_string().contains("repeated a collection page"));
}

#[test]
fn shared_transport_keeps_guest_and_account_requests_separate() {
    let session = |cookie, authuser, identity, delegated, version| {
        let mut session = json!({
            "cookie": cookie,
            "playback_cookie": "# Netscape HTTP Cookie File\n",
            "authuser": authuser,
            "data_sync_id": identity,
            "delegated_session_id": delegated,
            "client_version": version
        });
        if version == "client-b" {
            session["country"] = json!("DE");
        }
        Arc::new(serde_json::from_value::<Session>(session).unwrap())
    };
    let first = Catalog::with_session(Some(session(
        "SAPISID=synthetic-a",
        "1",
        "user-a||",
        None::<&str>,
        "client-a",
    )))
    .unwrap();
    let second = Catalog::with_session(Some(session(
        "SAPISID=synthetic-b",
        "2",
        "brand-b||user-b",
        Some("brand-b"),
        "client-b",
    )))
    .unwrap();
    let request = |catalog: &Catalog| {
        catalog
            .page_request("browse", json!({"browseId":"FEmusic_home"}), None)
            .unwrap()
            .build()
            .unwrap()
    };
    // Guests keep their first visitor, so YouTube's layout trials stay put.
    let visitor = |id| json!({"responseContext":{"visitorData":id}});
    remember_guest_visitor(&visitor("guest-visitor"));
    let first = request(&first);
    let guest = request(&Catalog::new().unwrap());
    remember_guest_visitor(&visitor("later-guest-visitor"));
    let second = request(&second);
    let next_guest = request(&Catalog::new().unwrap());
    for guest in [&guest, &next_guest] {
        for header in [
            "Cookie",
            "Authorization",
            "X-Goog-AuthUser",
            "X-Goog-PageId",
        ] {
            assert!(guest.headers().get(header).is_none());
        }
        assert_eq!(guest.headers()["X-Goog-Visitor-Id"], "guest-visitor");
        let body: Value =
            serde_json::from_slice(guest.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body["context"]["client"]["clientVersion"], CLIENT_VERSION);
        assert_eq!(body["context"]["client"]["hl"], "en");
        assert!(body["context"]["client"]["utcOffsetMinutes"].is_i64());
        assert!(body["context"]["client"].get("gl").is_none());
        assert!(body["context"].get("user").is_none());
    }
    assert_eq!(first.headers()["Cookie"], "SAPISID=synthetic-a");
    assert_eq!(second.headers()["Cookie"], "SAPISID=synthetic-b");
    assert_eq!(first.headers()["X-Goog-AuthUser"], "1");
    assert_eq!(second.headers()["X-Goog-AuthUser"], "2");
    assert_ne!(
        first.headers()["Authorization"],
        second.headers()["Authorization"]
    );
    for request in [&first, &second] {
        assert!(request.headers().get("X-Goog-Visitor-Id").is_none());
        assert!(request.headers()["Cookie"].is_sensitive());
        assert!(request.headers()["Authorization"].is_sensitive());
    }
    let first_body: Value =
        serde_json::from_slice(first.body().unwrap().as_bytes().unwrap()).unwrap();
    let second_body: Value =
        serde_json::from_slice(second.body().unwrap().as_bytes().unwrap()).unwrap();
    assert_eq!(first_body["context"]["client"]["clientVersion"], "client-a");
    assert_eq!(
        second_body["context"]["client"]["clientVersion"],
        "client-b"
    );
    assert!(
        first_body["context"]["client"].get("gl").is_none(),
        "A session saved before its country was captured lets YouTube choose"
    );
    assert_eq!(second_body["context"]["client"]["gl"], "DE");
    assert!(first_body["context"].get("user").is_none());
    assert_eq!(second_body["context"]["user"]["onBehalfOfUser"], "brand-b");
}

fn request_context(catalog: &Catalog, endpoint: &str) -> Value {
    let request = catalog
        .page_request(endpoint, json!({}), None)
        .unwrap()
        .build()
        .unwrap();
    let body: Value = serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
    body["context"].clone()
}

#[test]
fn restricted_mode_filters_catalog_reads_but_never_the_chosen_song() {
    let mut guest = Catalog::new().unwrap();
    assert!(request_context(&guest, "search").get("user").is_none());
    guest.content.restricted = true;
    for endpoint in ["browse", "search", "next", SUGGESTIONS_ENDPOINT] {
        assert_eq!(
            request_context(&guest, endpoint)["user"],
            json!({"enableSafetyMode": true})
        );
    }
    let session: Session = serde_json::from_value(json!({
        "cookie": "SAPISID=synthetic",
        "playback_cookie": "# Netscape HTTP Cookie File\n",
        "authuser": "0",
        "data_sync_id": "brand||user",
        "delegated_session_id": "brand",
        "client_version": "client"
    }))
    .unwrap();
    let mut brand = Catalog::with_session(Some(Arc::new(session))).unwrap();
    brand.content.restricted = true;
    assert_eq!(
        request_context(&brand, "browse")["user"],
        json!({"onBehalfOfUser": "brand", "enableSafetyMode": true})
    );
    assert_eq!(
        request_context(&brand, PLAYER_ENDPOINT)["user"],
        json!({"onBehalfOfUser": "brand"}),
        "History reports a song through the player, which Restricted Mode would refuse"
    );
}

#[test]
fn a_chosen_location_overrides_the_account_country() {
    let japan = Location::from_code("JP");
    let mut guest = Catalog::new().unwrap();
    guest.content.location = japan;
    assert_eq!(request_context(&guest, "browse")["client"]["gl"], "JP");
    let session: Session = serde_json::from_value(json!({
        "cookie": "SAPISID=synthetic",
        "playback_cookie": "# Netscape HTTP Cookie File\n",
        "authuser": "0",
        "data_sync_id": "user||",
        "client_version": "client",
        "country": "DE"
    }))
    .unwrap();
    let mut account = Catalog::with_session(Some(Arc::new(session))).unwrap();
    assert_eq!(request_context(&account, "browse")["client"]["gl"], "DE");
    account.content.location = japan;
    assert_eq!(request_context(&account, "browse")["client"]["gl"], "JP");
}

#[test]
fn suggestions_have_a_short_deadline_without_limiting_catalog_pages() {
    let catalog = Catalog::new().unwrap();
    let suggestions = catalog
        .page_request(
            "music/get_search_suggestions",
            json!({"input":"Song"}),
            None,
        )
        .unwrap()
        .build()
        .unwrap();
    assert_eq!(suggestions.timeout(), Some(&Duration::from_secs(4)));
    let browse = catalog
        .page_request("browse", json!({"browseId":"FEmusic_home"}), None)
        .unwrap()
        .build()
        .unwrap();
    assert!(browse.timeout().is_none());
}

#[test]
fn account_name_requires_a_signed_in_header() {
    let mut response = json!({"activeAccountHeaderRenderer":{
        "accountName":{"simpleText":"Test account"},
        "channelHandle":{"simpleText":"@test"},
        "accountPhoto":{"thumbnails":[{"url":"https://yt3.ggpht.com/test-account", "width":88}]}
    }});
    let account = Account::from_response(&response).unwrap();
    assert_eq!(account.name, "Test account");
    assert_eq!(account.handle, "@test");
    assert_eq!(
        account.thumbnail.as_deref(),
        Some("https://yt3.ggpht.com/test-account")
    );
    response["activeAccountHeaderRenderer"]
        .as_object_mut()
        .unwrap()
        .remove("accountPhoto");
    assert!(
        Account::from_response(&response)
            .unwrap()
            .thumbnail
            .is_none()
    );
    response["activeAccountHeaderRenderer"]["accountName"] = json!({});
    assert!(Account::from_response(&response).is_err());
    assert!(Account::from_response(&json!({})).is_err());
}

#[test]
fn continuation_keeps_its_page_token_and_originating_visitor() {
    let catalog = Catalog::new().unwrap();
    let response = continued_page(json!("original-visitor"), "page-token");
    let page = bind_first_page(&catalog, &response, "More").unwrap();
    assert_eq!(page.shelves.len(), 1);
    assert_eq!(page.shelves[0].items.len(), 1);
    let first = page.continuation.unwrap();
    assert_eq!(first.token(), "page-token");
    let response = continued_page(json!("later-visitor"), "next-page-token");
    let next = catalog
        .bind_page(
            parse_page(&response, "More").unwrap(),
            &response,
            Some(&first),
        )
        .unwrap()
        .continuation
        .unwrap();
    let request = catalog
        .page_request("browse", json!({"continuation":next.token()}), Some(&next))
        .unwrap()
        .build()
        .unwrap();
    let visitor = &request.headers()["X-Goog-Visitor-Id"];
    assert_eq!(visitor, "original-visitor");
    assert!(visitor.is_sensitive());
    let body: Value = serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
    assert_eq!(body["continuation"], "next-page-token");
    assert_eq!(request.url().host_str(), Some("music.youtube.com"));
    assert_eq!(request.url().path(), "/youtubei/v1/browse");
    let debug = format!("{next:?}");
    assert!(!debug.contains("visitor") && !debug.contains("token"));
}

#[test]
fn continuation_requires_the_exact_account_snapshot_before_preparing_a_request() {
    let session = || synthetic_session("2", "user||");
    let expected = session();
    let catalog = Catalog::with_session(Some(expected.clone())).unwrap();
    let response = continued_page(json!("visitor"), "token");
    let continuation = bind_first_page(&catalog, &response, "More")
        .unwrap()
        .continuation
        .unwrap();
    assert!(
        catalog
            .page_request("browse", json!({}), Some(&continuation))
            .is_ok()
    );
    for current in [None, Some(session())] {
        let other = catalog.for_session(current);
        assert!(
            other
                .page_request("browse", json!({}), Some(&continuation))
                .err()
                .unwrap()
                .to_string()
                .contains("account changed")
        );
    }
    let guest = Catalog::new().unwrap();
    let guest_context = bind_first_page(&guest, &response, "More")
        .unwrap()
        .continuation
        .unwrap();
    assert!(
        catalog
            .page_request("browse", json!({}), Some(&guest_context))
            .is_err()
    );
}

#[test]
fn hiding_an_artist_acts_for_the_page_reader_and_needs_youtubes_confirmation() {
    let response = artist_with_recommendations("page-visitor");
    let guest = Catalog::new().unwrap();
    let toggle = bind_first_page(&guest, &response, "Artist")
        .unwrap()
        .header
        .unwrap()
        .recommendations
        .unwrap();
    for (hide, token) in [(true, "hide-token_1"), (false, "unhide-token_2")] {
        let request = guest
            .hide_artist_request(&toggle, hide)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(request.url().path(), "/youtubei/v1/feedback");
        assert_eq!(request.headers()["X-Goog-Visitor-Id"], "page-visitor");
        assert!(request.headers().get("Cookie").is_none());
        let body: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body["feedbackTokens"], json!([token]));
    }
    let account = Catalog::with_session(Some(synthetic_session("0", "user||"))).unwrap();
    let error = account.hide_artist_request(&toggle, true).err().unwrap();
    assert!(error.to_string().contains("account changed"));

    assert!(confirm_feedback(&json!({"feedbackResponses":[{"isProcessed":true}]})).is_ok());
    for refused in [
        json!({}),
        json!({"feedbackResponses":[]}),
        json!({"feedbackResponses":[{"isProcessed":false}]}),
    ] {
        let error = confirm_feedback(&refused).unwrap_err().to_string();
        assert!(
            error.starts_with("YouTube") && !error.contains("library"),
            "{error}"
        );
    }
}

fn serve_once(reply: &'static str) -> (String, std::thread::JoinHandle<()>) {
    use std::{io::Write as _, net::TcpListener};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 1024];
        assert!(stream.read(&mut request).unwrap() > 0);
        stream.write_all(reply.as_bytes()).unwrap();
    });
    (format!("http://{address}"), server)
}

#[test]
fn a_late_page_is_asked_for_again_on_another_connection() {
    use std::{
        io::Write as _,
        net::{TcpListener, TcpStream},
    };

    let read = |held: usize, late: Duration| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut open = Vec::new();
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                if stream.read(&mut [0; 1024]).unwrap() == 0 {
                    break;
                }
                if open.len() >= held {
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                        .unwrap();
                }
                open.push(stream);
            }
            open.len()
        });
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let request = client.post(format!("http://{address}")).body("{}");
        let page = send_read(request, &Replies::new(late))
            .unwrap()
            .text()
            .unwrap();
        // An empty connection ends the count after the server handles the reply.
        drop(TcpStream::connect(address).unwrap());
        (page, server.join().unwrap())
    };
    // Nothing ever answers on the first connection, as when it died during sleep.
    assert_eq!(read(1, Duration::from_millis(50)), ("{}".into(), 2));
    assert_eq!(read(0, Duration::from_secs(5)), ("{}".into(), 1));
}

#[test]
fn a_sign_in_page_or_server_error_does_not_end_an_outage() {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();
    for (reply, online) in [
        ("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nLogin", false),
        (
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n",
            false,
        ),
        ("HTTP/1.1 204 No Content\r\n\r\n", true),
    ] {
        let (origin, server) = serve_once(reply);
        assert_eq!(answers(&client, &origin), online, "{reply}");
        server.join().unwrap();
    }
}

#[test]
fn requests_speak_socks_to_a_socks_proxy() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("socks5h://{}", listener.local_addr().unwrap());
    let (greetings, greeting) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut first = [0];
        listener.accept().unwrap().0.read_exact(&mut first).unwrap();
        greetings.send(first).unwrap();
    });
    crate::catalog::client_builder()
        .proxy(reqwest::Proxy::all(proxy).unwrap())
        .build()
        .unwrap()
        .get("https://music.youtube.com/")
        .send()
        .unwrap_err();
    assert_eq!(
        greeting.recv_timeout(Duration::from_secs(5)),
        Ok([5]),
        "SOCKS version 5"
    );
}

#[test]
fn busy_servers_and_broken_replies_may_be_asked_again() {
    let failure = |reply: &'static str| {
        let (origin, server) = serve_once(reply);
        let error = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(origin)
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(anyhow::Error::from)
            .and_then(read_response)
            .unwrap_err();
        server.join().unwrap();
        error
    };
    for reply in [
        "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"contents\":",
    ] {
        let error = failure(reply);
        assert!(temporary_failure(&error), "{reply}: {error:?}");
    }
    for reply in [
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{\"contents\":",
    ] {
        let error = failure(reply);
        assert!(!temporary_failure(&error), "{reply}: {error:?}");
    }
}

#[test]
fn invalid_page_visitors_fail_without_disclosing_the_value() {
    let catalog = Catalog::new().unwrap();
    for visitor in [
        json!(null),
        json!(42),
        json!("private-visitor\r\ninjected:value"),
    ] {
        let response = continued_page(visitor, "token");
        let error = bind_first_page(&catalog, &response, "More").unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("invalid page visitor"));
        assert!(!message.contains("private-visitor") && !message.contains("injected"));
    }
}

#[test]
fn local_timezone_is_cached_across_calls() {
    let expected = iana_time_zone::get_timezone().ok();
    let first = local_timezone();
    let second = local_timezone();
    assert_eq!(first, expected.as_deref());
    assert_eq!(first.map(str::as_ptr), second.map(str::as_ptr));
}
