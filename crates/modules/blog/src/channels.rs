//! The channels of the blog (docs/STREAMS.md): who may listen to each one.

use rwfw_core::streams::{Channels, rules};

pub fn declare(c: &mut Channels) {
    // A message with the id of a new post. The list is public, and so is its channel.
    c.channel("blog.posts", rules::anyone);
}
