//! The channels of the blog (docs/STREAMS.md): who may listen to each one.

use rwfw_core::streams::{Channels, rules};

pub fn declare(c: &mut Channels) {
    // A message with the id of a post created, changed or deleted (`src/events.rs`). The list is
    // public, and so is its channel.
    c.channel("blog.posts", rules::anyone);
    // A post's page: a message when the post changes. The page checks `blog.posts.view` at each
    // GET, its refresh too; the message carries only the id.
    c.channel("blog.posts.{post_id}", rules::anyone);
}
