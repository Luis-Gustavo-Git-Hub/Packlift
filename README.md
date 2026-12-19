# Packlift

Packlift is a GTK4 and libadwaita app for installing Linux packages and adding Windows games to your desktop menu. It checks a package's origin, architecture, and installation method before making changes, then tracks the programs it manages.

## Supported formats

| Format | Installation method |
| --- | --- |
| `.deb` | APT on Debian and Ubuntu. Other distributions use an Ubuntu 24.04 Toolbx container. |
| `.rpm` | DNF on Fedora and RHEL-based distributions, or Zypper on openSUSE. Other distributions use a Fedora Toolbx container. |
| `.pkg.tar.zst` | Pacman on Arch Linux or in an Arch Toolbx container. |
| `.flatpak`, `.flatpakref` | Flatpak installs the bundle or repository reference for your user account. |
| `.AppImage` | Stored by default in its own folder under `~/Appimagem`. Type 2 AppImages run in extraction mode. |
| `.tar.gz`, `.tar.xz` | Extracted locally and launched with a compatible executable. |
| `.exe`, `.msi`, `.setup` | Run a Windows installer with Wine or Proton. Existing `.exe` games can be added directly to the applications menu. |

## Install Packlift

Download `Packlift-x86_64.flatpak` and its SHA-256 checksum from [GitHub Releases](https://github.com/Luis-Gustavo-Git-Hub/Packlift/releases/latest). For the current application ID, see the [Flatpak manifest](io.github.luis_gustavo_git_hub.Packlift.json). The release workflow builds the bundle from the exact tagged commit. Install it with:

```sh
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user flathub org.gnome.Platform//49
flatpak install --user ./Packlift-x86_64.flatpak
flatpak run io.github.luis_gustavo_git_hub.Packlift
```

Open a package from your file manager with **Open With Packlift**, use **Open package**, or launch Packlift without a file to manage installed programs. In Packlift settings, choose **Set as default for supported files** to open compatible files with a double-click. This updates the file associations for your Linux account. Opening a package still takes you to the review screen before installation or launch.

If an AppImage shortcut does not open a window, use **Open** in Packlift's installed-program list and check **View Packlift logs** in the main menu for its launch output.

### Flatpak permissions

With system access enabled, **Your library** also lists apps installed through Flatpak for your account or system-wide. Combine search with filters for user or system Flatpaks, Windows apps and game shortcuts, Wine, Proton, local Linux apps, native packages, or Toolbx apps.

Open **Permissions…** from a Flatpak's three-dot menu to change network, display, audio and device access, filesystem and D-Bus rules, and environment variables. **Details** shows effective permissions and saved desktop portal grants. Use **Uninstall…** in the same menu to remove the selected installation. App data is kept by default. Select **Delete app data** in the confirmation to permanently remove saved data and settings for your account, including data shared with other installations of the same app. System installations may require administrator authorization.

Permission switches save as you change them. Use **Add rule** to apply a custom rule after filling in its fields. Overrides apply to your user account, including when the app was installed system-wide. Restart the app after saving. **Restore defaults…** removes its user overrides, while **Reset portal permissions…** clears its saved desktop portal grants.

### Store

Open **Store** to explore and search Flathub or configured Flatpak repositories. The catalog shows app icons and screenshots when the source provides them. After clicking **Install**, choose **For my account** or **For the system**, then select a repository that offers the app for that scope. Packlift asks before adding the official Flathub repository to a scope where it is missing. System installs use the host's Flatpak authorization, and online catalog artwork uses curl or wget on the host.

The **Library** button returns from the store in the same window. Use **Tab** and **Shift+Tab** to move between controls, **Enter** or **Space** to activate them, and the arrow keys to choose an item in a menu or selector. **Ctrl+F** focuses search in the library and store, and **Alt+Left** goes back from a nested page. Installation and removal progress appears over the current page.

### Updating from v0.1.0

Flatpak treats `io.github.luis_gustavo_git_hub.Packlift` as a separate app from `io.github.flatapk.Installer`. Install the new bundle and check your library before removing the previous installation. Host mode still uses your existing Packlift data directory. Enable host access and set your file associations again if you used those features. Sandbox mode has a separate library under the new ID, so add your local packages again there.

### Interface language

Packlift follows your system language. The interface is available in English, Portuguese (Brazil), Spanish, Russian, and Simplified Chinese. Logs and diagnostic output from external tools can remain in their original language.

## Windows games and programs

On x86-64, Packlift installs Wine WoW64 from Flathub for your account when a host Wine runtime is unavailable. The first Wine or Proton setup requires an internet connection. On x86-64, **GE-Proton (automatic)** is the default for new Windows programs unless you have chosen Wine in Settings. Packlift uses [UMU Launcher](https://github.com/Open-Wine-Components/umu-launcher) to download the latest GE-Proton and its Steam Linux Runtime while preparing a game. Proton can run games outside Steam and does not require Steam to be installed. New game shortcuts have their own prefix per runtime. New EXE and MSI installations use a private prefix tied to the installer. Removing their library entry keeps that prefix on disk. Existing shortcuts keep their current prefix, and **Use a separate Wine prefix** in the game settings lets you choose between an isolated or shared prefix. Switching keeps files and settings in the original prefix. Removing a shortcut keeps its private prefixes by default. The removal dialog offers an explicit option to delete those prefixes and their saves. Packlift keeps its shared prefix at `~/.local/share/flatapk/wine/prefix` and UMU's Proton files under `~/.local/share/flatapk/umu` with the default XDG data directory.

For a Windows `.exe`, choose **Install** to either install a program or game through its setup program, or add an already installed game to Packlift and the applications menu. The game shortcut launches the executable from its original folder, where its DLLs and other game files remain available. Packlift can use the Windows icon embedded in the executable. Removing a game shortcut leaves the game files in place.

Choose Wine or Proton when adding a Windows package. The main menu opens **Settings**, where you can set the default for new Windows programs. To change an existing program, open its three-dot menu in **Your library** and select **Change runtime…**. Choose Wine, GE-Proton (automatic), or a detected Proton version installed through UMU or Steam. Packlift updates that program and its desktop shortcut. UMU downloads Proton on first use when needed.

In a program's settings, open **Windows launch options** and click **Configure…** to edit its runtime and launch profile. The window has searchable **Game info**, **Game options**, **Runner options**, and **System options** tabs. Runner controls include DXVK, VKD3D-Proton, esync, fsync, fullscreen FSR, Proton anti-cheat runtime requests, DLL overrides, and diagnostic logging. System controls include GPU selection, MangoHud, GameMode, Gamescope resolution/window/FPS options, and CPU affinity. Proton-only settings stay saved when Wine is selected. Leave a value inherited to use Packlift's current default; this release does not yet include an editor for global Windows defaults.

Optional host tools are detected before launch. If Gamescope, MangoHud, GameMode, CPU affinity, or GPU selection is unavailable, Packlift skips that option and writes the reason to its log instead of preventing the game from starting. Gamescope HDR is experimental. Enabling BattlEye or Easy Anti-Cheat requests the Proton runtime support only; it does not make an unsupported game's anti-cheat compatible. Custom environment values and DLL overrides are passed as structured launch settings, not as shell commands.

Packlift checks for common Windows components and uses Winetricks when it finds a known dependency. Compressed installers and games may need manual configuration. Set per-program variables such as `WINEDLLOVERRIDES` from the program settings.

Close programs using the shared prefix before installing, uninstalling, or repairing. When possible, a failed installation restores the previous prefix. The latest Windows installation can be undone from the maintenance menu. Repairing the shared prefix re-runs saved installers and may require interaction; settings or documents inside the old prefix can be lost. Normal uninstallation uses the program's registered uninstaller when available and preserves the shared prefix.

## Linux containers and permissions

Native packages use the host distribution's package manager and request authorization through polkit. Toolbx and Podman must be installed on the host for container-based packages. Packlift reuses one container per distribution and forwards the graphical session, audio, and home directory to programs running inside it. On Fedora OSTree systems, RPM packages use Toolbx. Set `FLATAPK_UBUNTU_IMAGE`, `FLATAPK_FEDORA_IMAGE`, or `FLATAPK_ARCH_IMAGE` to override the default container images.

Packlift checks managed AppImages using their embedded update information or a custom source set in the library. A custom source can be a ZSync source, a direct HTTPS AppImage link with ETag or Last-Modified, or a release source such as `github|https://github.com/owner/project|*-x86_64.AppImage`. Use `gitlab`, `codeberg`, or `forgejo` for those services. A release pattern must match exactly one asset. Full downloads check the publisher's SHA-256 when the release provides it as an asset digest or a matching `.sha256` file. The first check of a full-download source can offer the current release because Packlift has no saved tag or HTTP validator yet. The GitHub Flatpak includes AppImageUpdate for x86_64 and aarch64. After an update, Packlift keeps up to three previous images. In **Previous AppImage versions**, you can select an image by the date it was saved and, when available, its version. New history entries store a SHA-256 checksum that Packlift verifies before restoring. Close the AppImage before updating or restoring it. Automatic installation for that AppImage pauses after a restore and resumes the next time you update it manually. AppImageUpdate is provided by [Package Forge](https://github.com/pkgforge-dev/AppImageUpdate) under the MIT license; its notice is installed with the Flatpak.

The **Updates** panel checks the host system through PackageKit (`pkcon`) or `rpm-ostree`, when available. System, Flatpak and supported AppImage updates default to a daily schedule while the user session is active. **Start Packlift with the system** is enabled by default; it creates a per-user autostart entry that runs checks in the background at sign-in without opening the window. On Fedora OSTree systems, updates are staged and may need a restart to finish. In the Flatpak build, host updates require Packlift's host access permission.

The GitHub Flatpak opens in sandbox mode when host access is unavailable. In this mode it can register and launch compatible type 2 AppImages and Linux TAR archives in its private library. Compatibility depends on the libraries and services available inside the Flatpak. The sandbox library and its logs are separate from the host library.

To install Flatpaks or use Toolbx, native package managers or Windows runtimes in the GitHub Flatpak, choose **Enable access to your system…** and copy the command shown in the dialog. Run it in your terminal as your user and reopen Packlift. This grants Packlift permission to run host commands with your account's access. Programs launched through Toolbx or Wine can access your home directory. Install packages only from sources you trust.

## Package integrity

Packlift calculates the SHA-256 digest of the package prepared for installation and checks a neighboring `.sha256` file when present. RPM signatures are checked against keys trusted by the host's `rpmkeys`. For detached `.sig` or `.asc` signatures, place a GPG keyring containing keys you have verified at `~/.local/share/flatapk/trustedkeys.gpg` or the equivalent XDG path. Packlift warns when it cannot verify a package signature. Operation details and `flatapk.log` are stored in Packlift's data directory.

## Development

Packlift's application and installer are written in Rust. To build locally, install Rust 1.85 or later, GTK 4.14 or later, libadwaita 1.4 or later, and the package inspection tools used by the formats you want to work with.

```sh
cargo build --locked --features gui
cargo run --locked --features gui
cargo run --locked --features gui -- /path/to/package.deb
```

The `sandbox-only` Cargo feature hides the host access prompt and keeps the Flatpak in sandbox mode. Build it with `cargo build --locked --features gui,sandbox-only`.

All application and CI integration code is written in Rust. `make test` runs the Rust library test target. The Flatpak build uses the GNOME SDK Rust extension and the checked-in Cargo lockfile and crate source list.

To build the x86-64 Flatpak locally, add Flathub and run:

```sh
flatpak-builder --user --install-deps-from=flathub --repo=flatpak-repo --force-clean \
  flatpak-build io.github.luis_gustavo_git_hub.Packlift.json
flatpak build-bundle flatpak-repo Packlift-x86_64.flatpak io.github.luis_gustavo_git_hub.Packlift
```

The Flatpak and the managed Toolbx images are intended for x86-64 hosts. The **Find and install missing libraries in the container** option can resolve missing shared libraries detected in a launcher through the container's configured repositories. **Repair…** retries that process on an existing container installation. Packages that need a different distribution release or an unavailable library require a compatible build.

| Toolbx image | 32-bit package and library support |
| --- | --- |
| Ubuntu | APT enables i386 alongside amd64. Installs i386 DEBs and available i386 libraries. |
| Fedora | DNF resolves i686 RPMs and libraries published for the image release. |
| openSUSE | Zypper uses the distribution's available `-32bit` libraries. Standalone 32-bit RPMs depend on what the image's repositories provide. |
| Arch Linux | Pacman enables the official multilib repository for `lib32-*` packages. Standalone i686 Arch packages require a separate Arch Linux 32 environment. |

Packlift rejects special files and archive links that point outside the program directory.

## License

GPL-3.0-only. See [LICENSE](LICENSE).

### Repository search

Store searches combine Flatpak remotes with a bundled desktop application index
from Fedora 43 AppStream and Ubuntu 24.04 main and universe (amd64 DEP-11).
Matching desktop IDs share a card. Choose the repository in the app details.
RPM and DEB installs require host access, Toolbx and rootless Podman. Packlift
uses DNF inside flatapk-fedora and APT inside flatapk-ubuntu. The first install
may download a container. Toolbx shares your home directory with the host.
Package availability depends on the configured repositories and architecture.
Refresh the snapshot with `python3 tools/catalog.py` using bsdtar and PyYAML.
