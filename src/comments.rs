//! Read-only comment continuations. Mutation endpoints and commands never leave this boundary.

use crate::{
    auth::Session,
    catalog::{Catalog, Continuation, entries, external_url, find, text, thumbnail},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::HashMap, ops::Range, sync::Arc};

#[derive(Clone, Debug, PartialEq)]
pub enum CommentLink {
    Web(reqwest::Url),
    /// A moment in a song, such as "3:08", which the web seeks to while that song plays.
    Timestamp {
        video_id: String,
        seconds: u32,
    },
}

#[derive(Clone, Debug)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub avatar: Option<String>,
    pub published: String,
    pub text: String,
    pub image: Option<CommentImage>,
    /// Byte ranges of `text` that open a web page or seek the song.
    pub links: Vec<(Range<usize>, CommentLink)>,
    pub likes: String,
    pub liked: bool,
    pub creator: bool,
    pub verified: bool,
    pub pinned: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CommentImage {
    pub url: String,
    pub aspect_ratio: f32,
}

#[derive(Clone, Debug)]
pub struct Thread {
    pub comment: Comment,
    pub replies_label: String,
    pub replies: Option<Continuation>,
    pub children: Vec<Thread>,
}

#[derive(Clone, Debug)]
pub struct Sort {
    pub label: String,
    pub subtitle: Option<String>,
    pub selected: bool,
    pub continuation: Continuation,
}

/// The web's "Add a comment" entry when it asks the viewer to sign in first.
#[derive(Clone, Debug)]
pub struct SignInPrompt {
    pub placeholder: String,
    pub avatar: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub count: Option<String>,
    pub sign_in: Option<SignInPrompt>,
    pub sorts: Vec<Sort>,
    pub comments: Vec<Thread>,
    pub continuation: Option<Continuation>,
    pub message: Option<String>,
}

pub(crate) fn watch_comments(
    response: &Value,
    session: Option<Arc<Session>>,
) -> Result<Option<Continuation>> {
    let tabs = &response["contents"]["singleColumnMusicWatchNextResultsRenderer"]["tabbedRenderer"]
        ["watchNextTabbedResultsRenderer"]["tabs"];
    let token = entries(tabs).find_map(|tab| {
        let tab = &tab["tabRenderer"];
        if tab["unselectable"] == true {
            return None;
        }
        entries(&tab["content"]["sectionListRenderer"]["continuations"])
            .find_map(|entry| entry["reloadContinuationData"]["continuation"].as_str())
    });
    token
        .map(|token| Continuation::from_response(token, response, session))
        .transpose()
}

impl Catalog {
    pub fn comments(&self, continuation: &Continuation) -> Result<Page> {
        let response = self.request_with_continuation(
            "next",
            json!({"continuation":continuation.token()}),
            Some(continuation),
        )?;
        parse_page(&response, self.session.clone())
    }
}

fn continuation(
    value: &Value,
    response: &Value,
    session: Option<Arc<Session>>,
) -> Result<Option<Continuation>> {
    let token = value
        .pointer("/continuationItemRenderer/continuationEndpoint/continuationCommand/token")
        .or_else(|| {
            value.pointer(
                "/continuationItemRenderer/button/buttonRenderer/command/continuationCommand/token",
            )
        })
        .or_else(|| value.pointer("/reloadContinuationData/continuation"))
        .or_else(|| value.pointer("/nextContinuationData/continuation"))
        .and_then(Value::as_str);
    token
        .map(|token| Continuation::from_response(token, response, session))
        .transpose()
}

/// Join modern entity payloads to ordered thread renderers. Older guest responses may
/// still carry commentRenderer inline; both produce the same read-only values.
pub(crate) fn parse_page(response: &Value, session: Option<Arc<Session>>) -> Result<Page> {
    let entities: HashMap<_, _> =
        entries(&response["frameworkUpdates"]["entityBatchUpdate"]["mutations"])
            .filter_map(|mutation| Some((mutation["entityKey"].as_str()?, &mutation["payload"])))
            .collect();
    let mut page = Page::default();
    let mut recognized = false;
    let actions = ["onResponseReceivedEndpoints", "onResponseReceivedActions"]
        .into_iter()
        .flat_map(|key| entries(&response[key]));
    for action in actions {
        for items in [
            "reloadContinuationItemsCommand",
            "appendContinuationItemsAction",
        ]
        .into_iter()
        .filter_map(|command| action[command]["continuationItems"].as_array())
        {
            recognized = true;
            parse_items(items, response, &session, &entities, &mut page)?;
        }
    }
    let legacy = &response["continuationContents"];
    for owner in ["itemSectionContinuation", "sectionListContinuation"]
        .into_iter()
        .filter_map(|kind| legacy.get(kind))
    {
        recognized = true;
        if let Some(items) = owner["contents"].as_array() {
            parse_items(items, response, &session, &entities, &mut page)?;
        }
        for item in entries(&owner["continuations"]) {
            if let Some(token) = continuation(item, response, session.clone())? {
                page.continuation = Some(token);
            }
        }
    }
    ensure!(recognized, "YouTube Music returned no readable comments");
    Ok(page)
}

fn parse_items(
    items: &[Value],
    response: &Value,
    session: &Option<Arc<Session>>,
    entities: &HashMap<&str, &Value>,
    page: &mut Page,
) -> Result<()> {
    for item in items {
        if let Some(header) = item.get("commentsHeaderRenderer") {
            let count = text(&header["countText"]);
            if !count.is_empty() {
                page.count = Some(count);
            }
            let simplebox = &header["createRenderer"]["commentSimpleboxRenderer"];
            if simplebox
                .pointer("/prepareAccountEndpoint/signInEndpoint")
                .is_some()
            {
                page.sign_in = Some(SignInPrompt {
                    placeholder: text(&simplebox["placeholderText"]),
                    avatar: thumbnail(&simplebox["authorThumbnail"]),
                });
            }
            for sort in entries(&header["sortMenu"]["sortFilterSubMenuRenderer"]["subMenuItems"]) {
                if let Some(token) = continuation(&sort["continuation"], response, session.clone())?
                {
                    page.sorts.push(Sort {
                        label: sort["title"].as_str().unwrap_or("Top comments").to_owned(),
                        subtitle: sort["subtitle"].as_str().map(str::to_owned),
                        selected: sort["selected"] == true,
                        continuation: token,
                    });
                }
            }
        } else if let Some(thread) = item.get("commentThreadRenderer") {
            let comment = parse_comment(thread, entities)?;
            let replies = &thread["replies"]["commentRepliesRenderer"];
            let mut children = Page::default();
            if let Some(items) = replies["contents"]
                .as_array()
                .or_else(|| replies["subThreads"].as_array())
            {
                parse_items(items, response, session, entities, &mut children)?;
            }
            page.comments.push(Thread {
                comment,
                replies_label: text(&replies["viewReplies"]["buttonRenderer"]["text"]),
                replies: children.continuation,
                children: children.comments,
            });
        } else if item.get("commentViewModel").is_some() || item.get("commentRenderer").is_some() {
            page.comments.push(Thread {
                comment: parse_comment(item, entities)?,
                replies_label: String::new(),
                replies: None,
                children: Vec::new(),
            });
        } else if let Some(token) = continuation(item, response, session.clone())? {
            page.continuation = Some(token);
        } else if let Some(message) = item.get("messageRenderer") {
            page.message = Some(text(&message["text"]));
        } else if let Some(contents) = item
            .pointer("/itemSectionRenderer/contents")
            .and_then(Value::as_array)
        {
            parse_items(contents, response, session, entities, page)?;
        }
    }
    Ok(())
}

fn parse_comment(value: &Value, entities: &HashMap<&str, &Value>) -> Result<Comment> {
    if let Some(old) = value
        .pointer("/comment/commentRenderer")
        .or_else(|| value.get("commentRenderer"))
    {
        return Ok(Comment {
            id: old["commentId"]
                .as_str()
                .context("Comment has no ID")?
                .to_owned(),
            author: text(&old["authorText"]),
            avatar: thumbnail(&old["authorThumbnail"]),
            published: text(&old["publishedTimeText"]),
            text: text(&old["contentText"]),
            image: None,
            links: run_links(&old["contentText"]),
            likes: text(&old["voteCount"]),
            liked: old["isLiked"] == true,
            creator: old["authorIsChannelOwner"] == true,
            verified: old.get("authorCommentBadge").is_some(),
            pinned: old
                .pointer("/pinnedCommentBadge/pinnedCommentBadgeRenderer/label")
                .map(text),
        });
    }
    let model = value
        .pointer("/commentViewModel/commentViewModel")
        .or_else(|| value.get("commentViewModel"))
        .context("YouTube Music returned an unreadable comment")?;
    let key = model["commentKey"]
        .as_str()
        .context("Comment has no entity key")?;
    let entity = entities
        .get(key)
        .and_then(|payload| payload.get("commentEntityPayload"))
        .context("YouTube Music omitted a comment entity")?;
    let properties = &entity["properties"];
    let author = &entity["author"];
    let toolbar = &entity["toolbar"];
    let state = properties["toolbarStateKey"]
        .as_str()
        .and_then(|key| entities.get(key))
        .map(|payload| &payload["engagementToolbarStateEntityPayload"]);
    let pinned = model
        .pointer("/pinnedText")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| find(model, "pinnedCommentBadgeRenderer").map(|badge| text(&badge["label"])))
        .filter(|text| !text.is_empty())
        .or_else(|| (properties["isPinned"] == true).then(|| "Pinned".to_owned()));
    let liked = state.is_some_and(|state| state["likeState"] == "TOOLBAR_LIKE_STATE_LIKED");
    Ok(Comment {
        id: properties["commentId"]
            .as_str()
            .context("Comment has no ID")?
            .to_owned(),
        author: author["displayName"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        avatar: author["avatarThumbnailUrl"]
            .as_str()
            .filter(|url| url.starts_with("https://"))
            .map(str::to_owned),
        published: properties["publishedTime"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        text: properties
            .pointer("/content/content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        image: model["commentSurfaceKey"]
            .as_str()
            .and_then(|key| entities.get(key))
            .and_then(|surface| {
                let attachment = surface.pointer(
                    "/commentSurfaceEntityPayload/imageAttachmentViewModel/commentImageAttachmentViewModel",
                )?;
                let ratio = attachment["aspectRatio"].as_f64()? as f32;
                let url = entries(&attachment["image"]["sources"])
                    .filter_map(|source| source["url"].as_str())
                    .find(|url| url.starts_with("https://"))?;
                (ratio.is_finite() && ratio > 0.).then(|| CommentImage {
                    url: url.to_owned(),
                    aspect_ratio: ratio,
                })
            }),
        links: command_links(&properties["content"]),
        likes: toolbar[if liked {
            "likeCountLiked"
        } else {
            "likeCountNotliked"
        }]
        .as_str()
        .unwrap_or_default()
        .to_owned(),
        liked,
        creator: author["isCreator"] == true,
        verified: author["isVerified"] == true,
        pinned,
    })
}

fn comment_link(label: &str, command: &Value) -> Option<CommentLink> {
    if label.is_empty() || label.contains(['\n', '\r']) {
        return None;
    }
    if let Some(url) = command.pointer("/urlEndpoint/url") {
        return external_url(url).map(CommentLink::Web);
    }
    let watch = command.get("watchEndpoint")?;
    let seconds = match watch.get("startTimeSeconds") {
        Some(seconds) => u32::try_from(seconds.as_u64()?).ok()?,
        None if matches!(label, "0:00" | "00:00" | "0:00:00") => 0,
        // A link to a whole video, not a moment in this one.
        None => return None,
    };
    Some(CommentLink::Timestamp {
        video_id: watch["videoId"].as_str()?.to_owned(),
        seconds,
    })
}

/// Links in an older comment's text runs.
fn run_links(content: &Value) -> Vec<(Range<usize>, CommentLink)> {
    let mut offset = 0;
    entries(&content["runs"])
        .filter_map(|run| {
            let label = run["text"].as_str()?;
            let start = offset;
            offset += label.len();
            Some((
                start..offset,
                comment_link(label, &run["navigationEndpoint"])?,
            ))
        })
        .collect()
}

/// Links in a comment entity's text, whose runs count UTF-16 code units like JavaScript.
fn command_links(content: &Value) -> Vec<(Range<usize>, CommentLink)> {
    let text = content["content"].as_str().unwrap_or_default();
    entries(&content["commandRuns"])
        .filter_map(|run| {
            let start = usize::try_from(run["startIndex"].as_u64().unwrap_or(0)).ok()?;
            let length = usize::try_from(run["length"].as_u64()?).ok()?;
            let range = utf16_range(text, start, start.checked_add(length)?)?;
            let link = comment_link(text.get(range.clone())?, &run["onTap"]["innertubeCommand"])?;
            Some((range, link))
        })
        .collect()
}

fn utf16_range(text: &str, start: usize, end: usize) -> Option<Range<usize>> {
    let mut units = 0;
    let mut begin = None;
    for (byte, character) in text.char_indices() {
        if units == start {
            begin = Some(byte);
        }
        if units == end {
            return Some(begin?..byte);
        }
        units += character.len_utf16();
    }
    (units == end && start < end).then_some(begin?..text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        serde_json::from_str(match name {
            "initial" => include_str!("fixtures/comments/initial.json"),
            "replies" => include_str!("fixtures/comments/replies.json"),
            "continuation" => include_str!("fixtures/comments/continuation.json"),
            "disabled" => include_str!("fixtures/comments/disabled.json"),
            _ => panic!(),
        })
        .unwrap()
    }

    #[test]
    fn an_attachment_belongs_to_the_comment_that_references_its_surface() {
        let mut response = fixture("initial");
        let thread = response["onResponseReceivedEndpoints"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .filter_map(|action| {
                action["reloadContinuationItemsCommand"]["continuationItems"].as_array_mut()
            })
            .flatten()
            .find_map(|item| item.get_mut("commentThreadRenderer"))
            .unwrap();
        thread["commentViewModel"]["commentViewModel"]["commentSurfaceKey"] = json!("top-surface");
        let url = "https://i.ytimg.com/c_exp/example/image.webp?signature=public-test";
        response["frameworkUpdates"]["entityBatchUpdate"]["mutations"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "entityKey": "top-surface",
                "payload": {"commentSurfaceEntityPayload": {
                    "imageAttachmentViewModel": {"commentImageAttachmentViewModel": {
                        "aspectRatio": 1.25,
                        "image": {"sources": [{"url": url, "width": 500, "height": 400}]}
                    }}
                }}
            }));
        let page = parse_page(&response, None).unwrap();
        let image = page.comments[0].comment.image.as_ref().unwrap();
        assert_eq!(image.url, url);
        assert_eq!(image.aspect_ratio, 1.25);
        assert!(page.comments[1].comment.image.is_none());
    }

    #[test]
    fn comments_join_entities_in_thread_order_and_keep_only_read_data() {
        let page = parse_page(&fixture("initial"), None).unwrap();
        assert_eq!(page.count.as_deref(), Some("1,234 Comments"));
        assert_eq!(
            page.comments
                .iter()
                .map(|thread| thread.comment.id.as_str())
                .collect::<Vec<_>>(),
            ["top-comment", "second-comment"]
        );
        let first = &page.comments[0];
        assert_eq!(first.comment.author, "@artist");
        assert!(
            first
                .comment
                .text
                .starts_with("A song for everyone.\nThanks")
        );
        assert!(first.comment.liked && first.comment.creator && first.comment.verified);
        assert_eq!(first.comment.pinned.as_deref(), Some("Pinned by @artist"));
        assert_eq!(first.comment.likes, "1.2K");
        assert_eq!(first.replies_label, "2 replies");
        assert_eq!(first.replies.as_ref().unwrap().token(), "replies-page");
        assert_eq!(page.continuation.unwrap().token(), "comments-page-2");
        assert_eq!(page.sorts[1].label, "Newest");
        assert_eq!(page.sorts[1].continuation.token(), "new-sort");
        assert!(page.sorts[0].selected);
        let prompt = page.sign_in.unwrap();
        assert_eq!(prompt.placeholder, "Add a comment...");
        assert!(prompt.avatar.unwrap().contains("default-user"));
    }

    #[test]
    fn only_a_sign_in_entry_becomes_a_prompt() {
        let mut signed_in = fixture("initial");
        let simplebox = signed_in
            .pointer_mut("/onResponseReceivedEndpoints/0/reloadContinuationItemsCommand/continuationItems/0/commentsHeaderRenderer/createRenderer/commentSimpleboxRenderer")
            .unwrap();
        simplebox["prepareAccountEndpoint"] = Value::Null;
        simplebox["submitButton"] = json!({"buttonRenderer": {}});
        assert!(parse_page(&signed_in, None).unwrap().sign_in.is_none());
    }

    #[test]
    fn comment_links_cover_their_text_after_wide_characters() {
        let mut response = fixture("initial");
        response["frameworkUpdates"]["entityBatchUpdate"]["mutations"][1]["payload"]["commentEntityPayload"]
            ["properties"]["content"] = json!({
            "content": "🤘🏼 3:08 the operatic part, more at https://example.com/live and a link to 4:10",
            "commandRuns": [
                {"startIndex": 5, "length": 4, "onTap": {"innertubeCommand": {
                    "watchEndpoint": {"videoId": "fJ9rUzIMcZQ", "startTimeSeconds": 188}}}},
                {"startIndex": 37, "length": 24, "onTap": {"innertubeCommand": {
                    "urlEndpoint": {"url": "https://example.com/live"}}}},
                {"startIndex": 76, "length": 4, "onTap": {"innertubeCommand": {
                    "watchEndpoint": {"videoId": "another-vid"}}}}
            ]
        });
        let mut legacy = fixture("continuation");
        legacy.pointer_mut("/onResponseReceivedEndpoints/0/appendContinuationItemsAction/continuationItems/0/commentThreadRenderer/comment/commentRenderer/contentText").unwrap()["runs"] = json!([
            {"text": "0:00", "navigationEndpoint": {"watchEndpoint": {"videoId": "fJ9rUzIMcZQ"}}},
            {"text": " still a classic"}
        ]);
        let page = parse_page(&response, None).unwrap();
        let legacy = parse_page(&legacy, None).unwrap();
        let labeled = |comment: &Comment| {
            comment
                .links
                .iter()
                .map(|(range, link)| {
                    (
                        comment.text.get(range.clone()).unwrap().to_owned(),
                        link.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let moment = |seconds| CommentLink::Timestamp {
            video_id: "fJ9rUzIMcZQ".into(),
            seconds,
        };
        assert_eq!(
            labeled(&page.comments[1].comment),
            [
                ("3:08".to_owned(), moment(188)),
                (
                    "https://example.com/live".to_owned(),
                    CommentLink::Web("https://example.com/live".parse().unwrap())
                ),
            ]
        );
        assert_eq!(
            labeled(&legacy.comments[0].comment),
            [("0:00".to_owned(), moment(0))]
        );
    }

    #[test]
    fn replies_and_paging_keep_their_own_continuations() {
        let replies = parse_page(&fixture("replies"), None).unwrap();
        assert_eq!(
            replies.comments[0].comment.text,
            "Thank you for sharing this."
        );
        assert_eq!(replies.continuation.unwrap().token(), "replies-page-2");
        assert!(replies.count.is_none() && replies.sorts.is_empty());
        let nested = &replies.comments[0].children[0];
        assert_eq!(nested.comment.text, "A reply to the reply.");
        assert_eq!(nested.replies.as_ref().unwrap().token(), "nested-tail");
        let more = parse_page(&fixture("continuation"), None).unwrap();
        assert_eq!(more.comments[0].comment.author, "@guest");
        assert_eq!(more.comments[0].comment.text, "A classic.");
        assert_eq!(more.continuation.unwrap().token(), "comments-page-3");
    }

    #[test]
    fn disabled_and_empty_comments_are_valid_but_missing_entities_are_errors() {
        let page = parse_page(&fixture("disabled"), None).unwrap();
        assert_eq!(page.message.as_deref(), Some("Comments are turned off."));
        assert!(page.comments.is_empty() && page.continuation.is_none());
        assert!(parse_page(&json!({"onResponseReceivedEndpoints":[{"reloadContinuationItemsCommand":{"continuationItems":[]}}]}), None).unwrap().comments.is_empty());
        let mut broken = fixture("initial");
        broken["frameworkUpdates"] = Value::Null;
        assert!(parse_page(&broken, None).is_err());
        assert!(parse_page(&json!({}), None).is_err());
    }

    #[test]
    fn watch_uses_the_comments_section_token_and_honors_unselectable() {
        let response = |disabled| {
            json!({"contents":{"singleColumnMusicWatchNextResultsRenderer":{"tabbedRenderer":{"watchNextTabbedResultsRenderer":{"tabs":[
                {"tabRenderer":{"title":"Localized comments", "unselectable":disabled,"content":{"sectionListRenderer":{"targetId":"abcdefghijk","continuations":[{"reloadContinuationData":{"continuation":"watch-comments"}}]}}}}
            ]}}}}})
        };
        assert_eq!(
            watch_comments(&response(false), None)
                .unwrap()
                .unwrap()
                .token(),
            "watch-comments"
        );
        assert!(watch_comments(&response(true), None).unwrap().is_none());
    }

    #[test]
    fn comments_tokens_cannot_cross_accounts_even_before_an_http_request() {
        let session = Arc::new(serde_json::from_value(json!({"cookie":"synthetic","playback_cookie":"synthetic","authuser":"0","data_sync_id":"first","client_version":"synthetic"})).unwrap());
        let page = parse_page(&fixture("initial"), Some(session)).unwrap();
        let error = Catalog::new()
            .unwrap()
            .comments(page.continuation.as_ref().unwrap())
            .unwrap_err();
        assert!(format!("{error:#}").contains("account changed"));
    }

    #[test]
    #[ignore = "reads public guest comments, sort, replies and pagination from YouTube Music"]
    fn live_public_comments() {
        let catalog = Catalog::new().unwrap();
        let response = catalog
            .request("next", json!({"videoId":"dQw4w9WgXcQ","isAudioOnly":true}))
            .unwrap();
        let token = watch_comments(&response, None)
            .unwrap()
            .expect("comments tab");
        let first = catalog.comments(&token).unwrap();
        assert!(!first.comments.is_empty());
        assert!(
            first.sign_in.is_some(),
            "Guests are asked to sign in to comment"
        );
        let more = catalog
            .comments(first.continuation.as_ref().unwrap())
            .unwrap();
        assert!(!more.comments.is_empty());
        assert_ne!(first.comments[0].comment.id, more.comments[0].comment.id);
        let reply = first
            .comments
            .iter()
            .find_map(|thread| thread.replies.as_ref())
            .unwrap();
        assert!(!catalog.comments(reply).unwrap().comments.is_empty());
        let newest = first
            .sorts
            .iter()
            .find(|sort| sort.label.contains("New"))
            .unwrap();
        assert!(
            !catalog
                .comments(&newest.continuation)
                .unwrap()
                .comments
                .is_empty()
        );
        let disabled = catalog
            .request("next", json!({"videoId":"XqZsoesa55w","isAudioOnly":true}))
            .unwrap();
        assert!(watch_comments(&disabled, None).unwrap().is_none());
    }
}
