//! The channels of the demo (docs/STREAMS.md): who may listen to each one.

use rwfw_core::streams::{Channels, rules};

pub fn declare(c: &mut Channels) {
    // The progress of an export. Its page is public in the demo, and so is its channel; in an
    // app the rule checks that the export is the user's.
    c.channel("demo.exports.{id}", rules::anyone);
}
