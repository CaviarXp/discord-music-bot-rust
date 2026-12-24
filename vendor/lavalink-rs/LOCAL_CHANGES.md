# Local change to lavalink-rs 0.15.0

The optional `manual-track-end` feature leaves queue advancement to the
application's track-end callback. The upstream client otherwise advances the
queue before calling that callback, which caused the bot to advance it twice.
The default behavior remains unchanged when the feature is off.

The original MPL-2.0 license is in `LICENSE`. When upgrading the client, review
the track-end handling in `src/node.rs` and remove this change if upstream
provides an equivalent option.
