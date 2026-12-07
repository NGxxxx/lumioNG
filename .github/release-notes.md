> [!NOTE]
> LumioNG is in early development: some features may have bugs or not work in every setup yet.
> Please [report problems or suggest improvements](https://github.com/NGxxxx/lumioNG/issues) —
> feedback decides what gets fixed first. All features are free, with no Pro tier.

## Downloads

| OS | Installer | Portable (no install) |
|---|---|---|
| **Windows 10/11** (x64) | `lumio-ng_{{VERSION}}_x64-setup.exe` or `lumio-ng_{{VERSION}}_x64_en-US.msi` | `LumioNG_{{VERSION}}_x64_portable.zip` |
| **macOS 10.13+** (Apple Silicon + Intel) | `LumioNG_{{VERSION}}_universal.dmg` | `LumioNG_{{VERSION}}_universal_portable.app.zip` |
| **Linux** (x64) | `lumio-ng_{{VERSION}}_amd64.deb` (Debian/Ubuntu); other distros: use the AppImage | `lumio-ng_{{VERSION}}_x86_64.AppImage` |

### First launch

- **Windows:** the builds are not code-signed yet, so SmartScreen may say "Windows protected your PC".
  Click **More info → Run anyway**.
- **macOS:** the app is not notarized yet. Open it once with right-click → **Open**, or allow it in
  **System Settings → Privacy & Security → Open Anyway**. If macOS says the app "is damaged", run
  `xattr -cr /Applications/LumioNG.app`.
- **Linux AppImage:** `chmod +x lumio-ng_*.AppImage` and run it (glibc 2.35+: Ubuntu 22.04+, Debian 12+,
  Fedora 36+).

Portable builds still keep settings and saved connections in your user profile, the same place as
the installed app.

### Upgrading from 0.6.x

Connections, settings and the audit log are kept. The interface language is reset once to your system
language; pick it again in the menu if needed.

## What's new

<!-- Write the changes for this release here before publishing. -->
