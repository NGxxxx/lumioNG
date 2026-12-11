#!/usr/bin/env sh
# Regenerates crates/lumio-ui/ui/messages.slint (the translated branch of every message key Rust sends
# with `msg("key", …)`). The generator is the test in crates/lumio-app/src/msg.rs; the same test fails
# when the committed file is stale. Add new keys' texts to crates/lumio-ui/po/extra.json first (then
# run scripts/messages_to_po.sh) unless they already exist in crates/lumio-ui/po/en.json.
set -eu
cd "$(dirname "$0")/.."
LUMIO_WRITE_MESSAGES=1 cargo test -p lumio-app --bins msg::tests::messages_slint_is_generated_from_the_keys_sent_from_rust -- --exact
