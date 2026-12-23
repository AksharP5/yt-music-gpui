mod browse;
mod client;
mod credits;
mod home;
mod items;
mod json;
mod links;
mod locations;
mod playlist;
mod podcast;
#[cfg(test)]
pub(crate) mod tests;
mod types;

pub use browse::parse_page;
pub use client::Catalog;
pub(crate) use client::{
    ContentSettings, ORIGIN, PLAYER_ENDPOINT, SUGGESTIONS_ENDPOINT, client_builder,
    confirm_feedback, content_settings, guest_visitor, page_visitor, reachable, read_response,
    set_content_settings, shared_client,
};
pub(crate) use credits::{CreditRun, Credits};
#[cfg(test)]
pub(crate) use home::parse_home;
pub(crate) use items::{explicit, parse_item, track_details, wide_thumbnail};
pub(crate) use json::{
    duration, entries, external_url, thumbnail, valid_service_params, valid_video_id,
};
pub use json::{find, text};
pub use links::PastedLink;
pub(crate) use locations::{LOCATIONS, Location};
// Keep super:: imports for catalog/credits.rs intact without touching it.
use json::{valid_artist_id, valid_show_id};
pub(crate) use playlist::{
    playlist_metadata_visible, playlist_occurrences_visible, playlist_order_visible,
};
pub(crate) use podcast::{PODCAST_EPISODE, episode_context, episode_header};
pub use types::*;
pub(crate) use types::{
    ArtistSubscription, PlaybackActions, PlaylistEdits, PlaylistSuggestion, PlaylistSuggestions,
};
