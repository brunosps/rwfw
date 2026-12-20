//! The blog's events (docs/EVENTS.md): what happened to a post. Each one publishes on the channels
//! of the pages that show it, and the open pages refresh: the list by its block `posts`, a post's
//! page whole.

use rwfw_core::events::Event;

/// A post was created: the lists refresh.
#[derive(Event)]
#[event(broadcast = "blog.posts", id = post_id)]
pub struct PostCreated {
    pub post_id: i32,
}

/// A post was changed: the lists, and the post's own page.
#[derive(Event)]
#[event(broadcast = "blog.posts", id = post_id)]
#[event(broadcast = "blog.posts.{post_id}")]
pub struct PostUpdated {
    pub post_id: i32,
}

/// A post was deleted: the lists refresh.
#[derive(Event)]
#[event(broadcast = "blog.posts", id = post_id)]
pub struct PostDeleted {
    pub post_id: i32,
}
