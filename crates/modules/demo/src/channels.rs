//! The channels of the demo (docs/STREAMS.md): who may listen to each one.

use rwfw_core::streams::{Channels, rules};

pub fn declare(c: &mut Channels) {
    // The progress of an export. Its page is public in the demo, and so is its channel; in an
    // app the rule checks that the export is the user's.
    c.channel("demo.exports.{id}", rules::anyone);
    // The counters of a chain or a batch of `/demo/batch`: the page is public, and so is the
    // channel. The message is a hint to read the log again.
    c.channel("demo.batches.{id}", rules::anyone);
    // What goes to one device (docs/SOCKETS.md): only its socket subscribes, from the server
    // (`.channels` of the route), so no client may ask for it.
    c.channel("demo.devices.{id}", rules::nobody);
    // The devices page refreshes on it when a device comes, goes or changes. Public in the demo,
    // as the export's: the page is, and the message carries nothing but a hint to read again.
    c.channel("demo.devices", rules::anyone);
}
