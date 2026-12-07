#!/usr/bin/env sh
# Regenerates crates/lumio-app/po/vi/LC_MESSAGES/lumio-app.po from legacy/web/messages/{en,vi}.json
# and crates/lumio-app/po/extra.json. The converter lives in crates/lumio-app/src/i18n/po_gen.rs
# (test-only code); the same test fails in CI when the committed catalog is stale.
set -eu
cd "$(dirname "$0")/.."
LUMIO_WRITE_PO=1 cargo test -p lumio-app --bins i18n::po_gen::tests::generated_po_is_up_to_date -- --exact
