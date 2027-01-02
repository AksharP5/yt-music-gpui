//! Comment continuations, and the commands YouTube attaches to each comment and to the
//! comment box: votes, replies and new comments, or sign-in for guests.

use crate::{
    auth::Session,
    catalog::{
        BrowseLink, Catalog, Continuation, ORIGIN, PastedLink, PlaylistTarget, entries,
        external_url, find, link_start, preformatted_text, text, thumbnail, valid_video_id,
    },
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
    /// A YouTube link, which the web plays in place of the song.
    YouTube(String),
}

/// Where a comment control leads. YouTube sends guests to sign in, and an account a token
/// for the request: a vote's action, or the params of a new comment or reply.
#[derive(Clone, Debug, PartialEq)]
pub enum CommentAction {
    SignIn,
    Send(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Vote {
    #[default]
    None,
    Like,
    Dislike,
}

#[derive(Clone, Debug, Default)]
pub struct Toolbar {
    pub like: Option<CommentAction>,
    pub unlike: Option<CommentAction>,
    pub dislike: Option<CommentAction>,
    pub undislike: Option<CommentAction>,
    pub reply: Option<CommentAction>,
}

impl Toolbar {
    /// What pressing Like (or Dislike, with `like` false) sends from `current`, and the
    /// vote it leaves.
    pub fn press(&self, like: bool, current: Vote) -> Option<(&CommentAction, Vote)> {
        let (action, vote) = match (like, current) {
            (true, Vote::Like) => (&self.unlike, Vote::None),
            (true, _) => (&self.like, Vote::Like),
            (false, Vote::Dislike) => (&self.undislike, Vote::None),
            (false, _) => (&self.dislike, Vote::Dislike),
        };
        Some((action.as_ref()?, vote))
    }
}

/// The "Add a comment..." row above the comments.
#[derive(Clone, Debug)]
pub struct Composer {
    pub avatar: Option<String>,
    pub placeholder: String,
    pub submit: CommentAction,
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
    /// The like count while the viewer does not like the comment, and while they do.
    pub likes: String,
    pub likes_liked: String,
    pub vote: Vote,
    pub toolbar: Toolbar,
    /// The author's channel page, when YouTube links it.
    pub channel: Option<BrowseLink>,
    /// Whether the author owns the video.
    pub creator: bool,
    pub badge: Option<AuthorBadge>,
    pub pinned: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorBadge {
    /// An official artist channel.
    Artist,
    Verified,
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
    pub more_replies: Option<String>,
    pub children: Vec<Thread>,
}

#[derive(Clone, Debug)]
pub struct Sort {
    pub label: String,
    pub subtitle: Option<String>,
    pub selected: bool,
    pub continuation: Continuation,
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub count: Option<String>,
    pub composer: Option<Composer>,
    pub sorts: Vec<Sort>,
    pub comments: Vec<Thread>,
    pub continuation: Option<Continuation>,
    pub continuation_button: Option<String>,
    pub message: Option<String>,
}

/// A post YouTube may have taken without showing it back, so trying again could post it twice.
#[derive(Debug)]
pub struct MaybePosted;

impl std::fmt::Display for MaybePosted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("This may have been posted. Check before you try again.")
    }
}

impl std::error::Error for MaybePosted {}

/// The comment YouTube's answer to a new comment or reply shows: only that proves it was posted.
pub(crate) fn posted_comment(response: &Value, reply: bool) -> Result<Thread> {
    let statuses = entries(&response["actionResults"])
        .chain([&response["actionResult"]])
        .filter_map(|result| result["status"].as_str());
    for status in statuses {
        ensure!(
            status == "STATUS_SUCCEEDED",
            "YouTube did not post it ({status})"
        );
    }
    let action = if reply {
        "createCommentReplyAction"
    } else {
        "createCommentAction"
    };
    let contents = entries(&response["actions"])
        .find_map(|item| item[action].get("contents"))
        .ok_or(MaybePosted)?;
    let entities = entities(response);
    let mut page = Page::default();
    parse_items(
        std::slice::from_ref(contents),
        response,
        &None,
        &entities,
        &mut page,
    )
    .map_err(|_| MaybePosted)?;
    Ok(page.comments.into_iter().next().ok_or(MaybePosted)?)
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

fn entities(response: &Value) -> HashMap<&str, &Value> {
    entries(&response["frameworkUpdates"]["entityBatchUpdate"]["mutations"])
        .filter_map(|mutation| Some((mutation["entityKey"].as_str()?, &mutation["payload"])))
        .collect()
}

/// Join modern entity payloads to ordered thread renderers. Older guest responses may
/// still carry commentRenderer inline, without commands.
pub(crate) fn parse_page(response: &Value, session: Option<Arc<Session>>) -> Result<Page> {
    let entities = entities(response);
    let mut page = Page::default();
    let mut recognized = false;
    let actions = ["onResponseReceivedEndpoints", "onResponseReceivedActions"]
        .into_iter()
        .flat_map(|key| entries(&response[key]));
    for action in actions {
        for update in [
            "reloadContinuationItemsCommand",
            "appendContinuationItemsAction",
        ]
        .into_iter()
        .filter_map(|command| action.get(command))
        {
            recognized = true;
            // A thread whose replies were all deleted comes without a list.
            if let Some(items) = update["continuationItems"].as_array() {
                parse_items(items, response, &session, &entities, &mut page)?;
            }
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
            page.composer = composer(&header["createRenderer"]["commentSimpleboxRenderer"]);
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
                more_replies: children.continuation_button,
                children: children.comments,
            });
        } else if item.get("commentViewModel").is_some() || item.get("commentRenderer").is_some() {
            page.comments.push(Thread {
                comment: parse_comment(item, entities)?,
                replies_label: String::new(),
                replies: None,
                more_replies: None,
                children: Vec::new(),
            });
        } else if let Some(token) = continuation(item, response, session.clone())? {
            page.continuation = Some(token);
            page.continuation_button = item
                .pointer("/continuationItemRenderer/button/buttonRenderer")
                .map(|button| text(&button["text"]));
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
            text: preformatted_text(&old["contentText"]),
            image: None,
            links: run_links(&old["contentText"]),
            likes: text(&old["voteCount"]),
            likes_liked: text(&old["voteCount"]),
            vote: if old["isLiked"] == true {
                Vote::Like
            } else {
                Vote::None
            },
            toolbar: Toolbar::default(),
            creator: old["authorIsChannelOwner"] == true,
            channel: None,
            badge: old
                .get("authorCommentBadge")
                .is_some()
                .then_some(AuthorBadge::Verified),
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
    let vote = match state.and_then(|state| state["likeState"].as_str()) {
        Some("TOOLBAR_LIKE_STATE_LIKED") => Vote::Like,
        Some("TOOLBAR_LIKE_STATE_DISLIKED") => Vote::Dislike,
        _ => Vote::None,
    };
    let surface = model["toolbarSurfaceKey"]
        .as_str()
        .and_then(|key| entities.get(key))
        .map(|payload| &payload["engagementToolbarSurfaceEntityPayload"]);
    let toolbar = surface.map_or_else(Toolbar::default, toolbar);
    // A comment nobody likes has a space for its count.
    let count = |key: &str| {
        entity["toolbar"][key]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let name = author["displayName"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    Ok(Comment {
        id: properties["commentId"]
            .as_str()
            .context("Comment has no ID")?
            .to_owned(),
        channel: author
            .pointer("/channelCommand/innertubeCommand/browseEndpoint/browseId")
            .and_then(Value::as_str)
            .map(|id| BrowseLink::new(id, name.clone()))
            .filter(|channel| channel.validate().is_ok()),
        author: name,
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
        likes: count("likeCountNotliked"),
        likes_liked: count("likeCountLiked"),
        vote,
        toolbar,
        creator: author["isCreator"] == true,
        badge: if author["isArtist"] == true {
            Some(AuthorBadge::Artist)
        } else {
            (author["isVerified"] == true).then_some(AuthorBadge::Verified)
        },
        pinned,
    })
}

/// A guest's toolbar holds empty commands beside one sign-in command for all of them.
fn toolbar(surface: &Value) -> Toolbar {
    let sign_in = surface
        .pointer("/prepareAccountCommand/innertubeCommand/signInEndpoint")
        .is_some();
    let action = |key: &str, endpoint: &str, token: &str| {
        let command = surface.get(key)?.get("innertubeCommand")?;
        if let Some(token) = find(command, endpoint).and_then(|endpoint| endpoint[token].as_str()) {
            return Some(CommentAction::Send(token.to_owned()));
        }
        (sign_in || command.get("signInEndpoint").is_some()).then_some(CommentAction::SignIn)
    };
    let vote = |key| action(key, "performCommentActionEndpoint", "action");
    Toolbar {
        like: vote("likeCommand"),
        unlike: vote("unlikeCommand"),
        dislike: vote("dislikeCommand"),
        undislike: vote("undislikeCommand"),
        reply: action(
            "replyCommand",
            "createCommentReplyEndpoint",
            "createReplyParams",
        ),
    }
}

fn composer(simplebox: &Value) -> Option<Composer> {
    let submit = if let Some(params) = find(&simplebox["submitButton"], "createCommentEndpoint")
        .and_then(|endpoint| endpoint["createCommentParams"].as_str())
    {
        CommentAction::Send(params.to_owned())
    } else if simplebox
        .pointer("/prepareAccountEndpoint/signInEndpoint")
        .is_some()
    {
        CommentAction::SignIn
    } else {
        return None;
    };
    let placeholder = text(&simplebox["placeholderText"]);
    Some(Composer {
        avatar: thumbnail(&simplebox["authorThumbnail"]),
        placeholder: if placeholder.is_empty() {
            "Add a comment...".into()
        } else {
            placeholder
        },
        submit,
    })
}

fn comment_link(label: &str, command: &Value) -> Option<CommentLink> {
    let label = label.trim_end();
    if label.is_empty() || label.contains(['\n', '\r']) {
        return None;
    }
    if let Some(url) = command.pointer("/urlEndpoint/url") {
        return external_url(url).map(CommentLink::Web);
    }
    let truncated = label.ends_with("...") || label.ends_with('…');
    if !truncated && PastedLink::parse(label).is_some() {
        return Some(CommentLink::YouTube(label.to_owned()));
    }
    let Some(watch) = command.get("watchEndpoint") else {
        return PastedLink::parse(label).map(|_| CommentLink::YouTube(label.to_owned()));
    };
    let video_id = watch["videoId"].as_str().filter(|id| valid_video_id(id))?;
    if let Some(seconds) = link_start(watch, label) {
        return Some(CommentLink::Timestamp {
            video_id: video_id.to_owned(),
            seconds,
        });
    }
    if watch.get("startTimeSeconds").is_some() {
        return None;
    }
    let url = match watch["playlistId"].as_str().filter(|list| {
        PlaylistTarget::from_navigation(
            &json!({"watchEndpoint": {"videoId": video_id, "playlistId": list}}),
        )
        .is_some()
    }) {
        Some(list) => format!("{ORIGIN}/watch?v={video_id}&list={list}"),
        None => format!("{ORIGIN}/watch?v={video_id}"),
    };
    Some(CommentLink::YouTube(url))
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
    fn comments_join_entities_in_thread_order() {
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
        assert_eq!(first.comment.vote, Vote::Like);
        assert!(first.comment.creator);
        assert_eq!(first.comment.badge, Some(AuthorBadge::Artist));
        assert_eq!(first.comment.channel.as_ref().unwrap().id, "UCartist");
        assert_eq!(first.comment.pinned.as_deref(), Some("Pinned by @artist"));
        assert_eq!(first.comment.likes, "1.2K");
        assert_eq!(first.replies_label, "2 replies");
        assert_eq!(first.replies.as_ref().unwrap().token(), "replies-page");
        assert_eq!(page.continuation.unwrap().token(), "comments-page-2");
        assert_eq!(page.sorts[1].label, "Newest");
        assert_eq!(page.sorts[1].continuation.token(), "new-sort");
        assert!(page.sorts[0].selected);
    }

    #[test]
    fn comment_links_cover_their_text_after_wide_characters() {
        let mut response = fixture("initial");
        response["frameworkUpdates"]["entityBatchUpdate"]["mutations"][1]["payload"]["commentEntityPayload"]
            ["properties"]["content"] = json!({
            "content": "🤘🏼 3:08 the operatic part, more at https://example.com/live and a link to 4:10 or https://youtu.be/P0rCiKggBHI\r",
            "commandRuns": [
                {"startIndex": 5, "length": 4, "onTap": {"innertubeCommand": {
                    "watchEndpoint": {"videoId": "fJ9rUzIMcZQ", "startTimeSeconds": 188}}}},
                {"startIndex": 37, "length": 24, "onTap": {"innertubeCommand": {
                    "urlEndpoint": {"url": "https://example.com/live"}}}},
                {"startIndex": 76, "length": 4, "onTap": {"innertubeCommand": {
                    "watchEndpoint": {"videoId": "another-vid"}}}},
                {"startIndex": 84, "length": 29, "onTap": {"innertubeCommand": {
                    "watchEndpoint": {"videoId": "P0rCiKggBHI"}}}}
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
                (
                    "4:10".to_owned(),
                    CommentLink::YouTube("https://music.youtube.com/watch?v=another-vid".into())
                ),
                (
                    "https://youtu.be/P0rCiKggBHI\r".to_owned(),
                    CommentLink::YouTube("https://youtu.be/P0rCiKggBHI".into())
                ),
            ]
        );
        assert_eq!(
            labeled(&legacy.comments[0].comment),
            [("0:00".to_owned(), moment(0))]
        );
    }

    #[test]
    fn watch_endpoint_links_recover_truncated_and_schemeless_youtube_urls() {
        let watch = |endpoint: Value| json!({"watchEndpoint": endpoint});

        let schemeless = comment_link(
            "youtube.com/watch?v=P0rCiKggBHI",
            &watch(json!({"videoId": "P0rCiKggBHI"})),
        );
        assert_eq!(
            schemeless,
            Some(CommentLink::YouTube(
                "https://music.youtube.com/watch?v=P0rCiKggBHI".into()
            ))
        );
        let Some(CommentLink::YouTube(url)) = schemeless else {
            panic!("expected YouTube link");
        };
        assert_eq!(
            PastedLink::parse(&url),
            Some(PastedLink::Song {
                video_id: "P0rCiKggBHI".into(),
                start: None,
            })
        );

        assert_eq!(
            comment_link(
                "https://youtu.be/P0r...",
                &watch(json!({"videoId": "P0rCiKggBHI"})),
            ),
            Some(CommentLink::YouTube(
                "https://music.youtube.com/watch?v=P0rCiKggBHI".into()
            ))
        );

        let playlist = comment_link(
            "https://www.youtube.com/watch?v=P0rCiKggBHI&list=PL...",
            &watch(json!({"videoId": "P0rCiKggBHI", "playlistId": "PLabc_-1"})),
        );
        assert_eq!(
            playlist,
            Some(CommentLink::YouTube(
                "https://music.youtube.com/watch?v=P0rCiKggBHI&list=PLabc_-1".into()
            ))
        );
        let Some(CommentLink::YouTube(playlist_url)) = playlist else {
            panic!("expected playlist YouTube link");
        };
        assert!(matches!(
            PastedLink::parse(&playlist_url),
            Some(PastedLink::Queue(target))
                if target.request() == json!({"videoId": "P0rCiKggBHI", "playlistId": "PLabc_-1"})
        ));

        // Invalid playlist IDs are dropped while keeping the valid video link, matching PastedLink::parse.
        assert_eq!(
            comment_link(
                "https://youtu.be/P0r...",
                &watch(json!({"videoId": "P0rCiKggBHI", "playlistId": "../account"})),
            ),
            Some(CommentLink::YouTube(
                "https://music.youtube.com/watch?v=P0rCiKggBHI".into()
            ))
        );

        // Invalid video IDs and malformed startTimeSeconds stay unlinked.
        assert_eq!(
            comment_link(
                "https://youtu.be/bad...",
                &watch(json!({"videoId": "short"})),
            ),
            None
        );
        assert_eq!(
            comment_link(
                "3:08",
                &watch(json!({"videoId": "P0rCiKggBHI", "startTimeSeconds": -1})),
            ),
            None
        );

        // Explicit timestamps stay Timestamp links.
        assert_eq!(
            comment_link("0:00", &watch(json!({"videoId": "P0rCiKggBHI"})),),
            Some(CommentLink::Timestamp {
                video_id: "P0rCiKggBHI".into(),
                seconds: 0,
            })
        );
        assert_eq!(
            comment_link(
                "3:08",
                &watch(json!({"videoId": "P0rCiKggBHI", "startTimeSeconds": 188})),
            ),
            Some(CommentLink::Timestamp {
                video_id: "P0rCiKggBHI".into(),
                seconds: 188,
            })
        );
    }

    #[test]
    fn guests_get_sign_in_and_accounts_get_the_tokens_youtube_sent() {
        let guest = parse_page(&fixture("initial"), None).unwrap();
        let composer = guest.composer.unwrap();
        assert_eq!(composer.submit, CommentAction::SignIn);
        assert_eq!(composer.placeholder, "Add a comment...");
        let toolbar = &guest.comments[1].comment.toolbar;
        for action in [&toolbar.like, &toolbar.dislike, &toolbar.reply] {
            assert_eq!(action.as_ref(), Some(&CommentAction::SignIn));
        }

        let mut response = fixture("initial");
        response["onResponseReceivedEndpoints"][0]["reloadContinuationItemsCommand"]["continuationItems"]
            [0]["commentsHeaderRenderer"]["createRenderer"] = json!({
            "commentSimpleboxRenderer": {"submitButton": {"buttonRenderer": {"serviceEndpoint": {
                "createCommentEndpoint": {"createCommentParams": "new-comment-params"}
            }}}}
        });
        let perform = |action: &str| json!({"innertubeCommand": {"performCommentActionEndpoint": {"action": action}}});
        response["frameworkUpdates"]["entityBatchUpdate"]["mutations"][3]["payload"] = json!({
            "engagementToolbarSurfaceEntityPayload": {
                "likeCommand": perform("like-token"),
                "unlikeCommand": {"innertubeCommand": {"commandExecutorCommand": {"commands": [
                    {"performCommentActionEndpoint": {"action": "unlike-token"}}
                ]}}},
                "dislikeCommand": perform("dislike-token"),
                "undislikeCommand": perform("undislike-token"),
                "replyCommand": {"innertubeCommand": {"createCommentReplyDialogEndpoint": {"dialog": {
                    "commentReplyDialogRenderer": {"replyButton": {"buttonRenderer": {"serviceEndpoint": {
                        "createCommentReplyEndpoint": {"createReplyParams": "reply-params"}
                    }}}}
                }}}}
            }
        });
        response["frameworkUpdates"]["entityBatchUpdate"]["mutations"][1]["payload"]["commentEntityPayload"]
            ["toolbar"] = json!({"likeCountNotliked": " ", "likeCountLiked": "1"});
        let account = parse_page(&response, None).unwrap();
        let send = |token: &str| CommentAction::Send(token.into());
        assert_eq!(account.composer.unwrap().submit, send("new-comment-params"));
        let liked = &account.comments[0].comment;
        let plain = &account.comments[1].comment;
        assert_eq!(plain.toolbar.reply, Some(send("reply-params")));
        assert_eq!(
            (plain.likes.as_str(), plain.likes_liked.as_str()),
            ("", "1")
        );
        let press = |comment: &Comment, like| {
            comment
                .toolbar
                .press(like, comment.vote)
                .map(|(action, vote)| (action.clone(), vote))
        };
        assert_eq!(press(liked, true), Some((send("unlike-token"), Vote::None)));
        assert_eq!(
            press(liked, false),
            Some((send("dislike-token"), Vote::Dislike))
        );
        assert_eq!(press(plain, true), Some((send("like-token"), Vote::Like)));
        let mut disliked = plain.clone();
        disliked.vote = Vote::Dislike;
        assert_eq!(
            press(&disliked, false),
            Some((send("undislike-token"), Vote::None))
        );

        let bare = parse_page(&fixture("continuation"), None).unwrap();
        let toolbar = &bare.comments[0].comment.toolbar;
        assert!(toolbar.like.is_none() && toolbar.reply.is_none());
        assert!(
            parse_page(&fixture("disabled"), None)
                .unwrap()
                .composer
                .is_none()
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
        assert!(parse_page(&json!({"onResponseReceivedEndpoints":[{"appendContinuationItemsAction":{"targetId":"comment-replies-item"}}]}), None).unwrap().comments.is_empty());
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
