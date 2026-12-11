#!/usr/bin/env sh
# Regenerates crates/lumio-ui/po/vi/LC_MESSAGES/lumio-ui.po from crates/lumio-ui/po/{en,vi}.json
# (the 0.6.0 catalogs) and crates/lumio-ui/po/extra.json. The converter lives in crates/lumio-app/src/i18n/po_gen.rs
# (test-only code); the same test fails in CI when the committed catalog is stale.
set -eu
cd "$(dirname "$0")/.."
LUMIO_WRITE_PO=1 cargo test -p lumio-app --bins i18n::po_gen::tests::generated_po_is_up_to_date -- --exact
