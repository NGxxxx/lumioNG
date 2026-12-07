# Licensing

LumioNG is free and open source under the **GNU Affero General Public License v3.0 only**
([`LICENSE`](LICENSE), SPDX `AGPL-3.0-only`). Everyone may use it — at home or at work — at no cost.

Copyright © 2025-2026 NG and LumioNG contributors.

## Free, funded by sponsors

Every feature of LumioNG — connections and SSH tunnels, the data grid and inline editing, the
query console and pipeline builder, import / export, admin tools, change streams and the built-in
MCP server — is free on every connection, for personal and commercial use, with no trial period,
no time limit and no account.

Development is funded by voluntary donations through [Ko-fi](https://ko-fi.com/ngxxxx) and
[GitHub Sponsors](https://github.com/sponsors/NGxxxx).
Donating is optional and does not unlock features; it keeps the project maintained. If LumioNG saves you time at work, please consider it.

## Contributions

Contributions are licensed under the [AGPL v3.0](LICENSE), the same license as the project. No
separate agreement is needed. See [CONTRIBUTING.md](CONTRIBUTING.md).

## Third-party components

LumioNG bundles third-party libraries and fonts under their own licenses (MIT, Apache-2.0, BSD, ISC,
Zlib, MPL-2.0, Unicode-3.0, BSL-1.0 and similar; Slint under GPL-3.0-only, see below). They are listed in [`NOTICE`](NOTICE) (regenerate it with
`scripts/gen-notice.sh`); the AGPL does not change their licenses.

### Slint (GPL-3.0-only)

The user interface is built with the [Slint](https://slint.dev) toolkit (crates `slint`, `slint-build`
and `i-slint-*`). Slint is offered under a choice of `GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0
OR LicenseRef-Slint-Software-3.0`; LumioNG uses it under **GPL-3.0-only** and no other Slint license.

Combining the two is allowed by section 13 of both licenses: the AGPL v3.0 permits linking a covered work
with a work licensed under GPL v3.0 into a single combined work. The LumioNG code stays under the AGPL
v3.0 (including its network-interaction clause); the Slint parts stay under the GPL v3.0. In practice,
anyone distributing a LumioNG binary must offer the complete corresponding source of the whole program,
which the AGPL already requires.

## Trademarks

The AGPL covers the code, not the name. "LumioNG" and its logo identify the official builds: forks
and modified builds should use a different name and icon. MongoDB is a trademark of MongoDB, Inc.;
LumioNG is an independent project and is not affiliated with or endorsed by MongoDB, Inc.
