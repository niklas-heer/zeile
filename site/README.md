# Publishing Zeile

The Cloudflare Worker `zeile-site` serves [zeile.nheer.io](https://zeile.nheer.io) directly from [public](public/). The [Wrangler configuration](wrangler.jsonc) keeps zeile.nheer.com on the same Worker for [older editors](../decisions/2026-12-16_012332321_keep-the-original-zeile-registry-reachable-without-redirects.md). A redirect rule in the nheer.com zone sends visitors to the new host with the same path and query. It excludes `/registry/v1.json`. Keep that file reachable over HTTPS without redirects on both hosts.

## Build the documentation

From a full checkout, run `git fetch origin --tags` and `mise run site-build`. Use Node 22.22.2 or newer in the 22 series, 24.15 or newer in the 24 series, or Node 26 and npm. The task installs locked build dependencies, generates the pages, tests the site and checks the links. Set `ZEILE_BIN` to an absolute path to the release binary to test each downloadable tutorial variant as well.

Edit the [manual](docs/manual.html), [lessons](docs/learn.html), [help](docs/help.html) and [guides](../docs/) in the repository. The [exporter](../crates/zeile-plugin-host/examples/docs_reference.rs) uses the compiler, permission table and default keymaps. [The generator](docs/build.mjs) writes the site under `public/docs/`. Git ignores this directory. Rebuild before every deployment.

The current workspace version owns `/docs/` and its versioned URL. Older guides and manuals come from release tags. For releases before the first manual the site shows the tagged README. Search stays within the selected version. Historical builds never execute code from a tag.

### Add a release to the changelog

The generator builds the [changelog](https://zeile.nheer.io/changelog/) from the notes in [docs/releases](../docs/releases/). Write the notes for a new version there, then add its title to [changelog.json](docs/changelog.json). Add a picture with `image` and `alt` if one helps. Add a `summary` if the notes start with a heading. The build stops if a version has no title. Point the “What’s new” link on the homepage to the new entry.

The page leaves out the section “Install or upgrade” and links to the download page instead. Its dates come from the release tags.

### Preserve the reference for each release

Before tagging, run `node site/docs/build.mjs --archive` from the repository root after installing the locked site dependencies. Commit the matching file under `site/docs/archive/` with the release. Repeat the export if the reference, example sources or tutorial changes before publication.

The [reference exporter](../crates/zeile-plugin-host/examples/docs_reference.rs) reads the current compiler and keymaps. A Git tag alone cannot restore the generated API and shortcut pages. The compressed JSON keeps those inputs, examples, help and tutorial downloads with the version they describe. The [site tests](docs/test.mjs) check that links from the first published reference, v1.2.0, still work after an upgrade.

## Prepare the archives

From the repository root, update the workspace version, Cargo.lock, README, homepage and docs together. Check the real versions of the Arch and Homebrew packages before describing their availability. The macOS app has a separate [signing and notarization script](../scripts/release) that runs on a Mac.

```sh
mise run check
mise run site-build
scripts/release-linux
(cd build/release && sha256sum -c SHA256SUMS)
```

The [Linux script](../scripts/release-linux) uses mise to run Zig and cargo-zigbuild on x86-64 Linux. It targets glibc 2.39 and checks the stripped binary’s version and symbol requirements. Use GNU tar, binutils and coreutils. The script writes the archive and checksum file to `build/release/`. It publishes nothing.

Extract the archive into a fresh directory. Run `scripts/check-package <extracted-directory> <version>` on each platform with Python 3 available. This checks discovery, tests every plugin, packs all examples and renders the workshop. Run the packaged binary with `--version` and `doctor --json`, try the plugin commands in the README and render a scene. Use a temporary XDG configuration directory for plugin installation tests.

## Build the registry

From the repository root, run `scripts/build-registry /path/to/extracted/zeile` with Python 3.11 or newer before each deployment. It tests and packages each example, then writes `site/public/registry/v1.json`. Git ignores this generated file. Run `python3 site/check.py --release` to compare it with the release sources. Check it with `/path/to/extracted/zeile plugin registry --dir site/public/registry`. After deployment, run the same command without `--dir site/public/registry`.

## Check the plugin builder

Use the binary from the public download to test the [plugin builder](https://zeile.nheer.io/#studio). Try both layouts, change the panel title and toggle the jump list. Choose **Save .mr** and run `zeile plugin check` with the downloaded file. Only the version with jump actions should request permission to move around the editor.

Extract the Linux archive. Run `./zeile --scene board` and `./zeile --scene morrow`. Check the packaged [programming guide](../docs/programming.md) against the bundled plugin sources.

## Refresh the screenshots

Capture the scenes with the release binary. For example, run these commands from the repository root with ImageMagick installed.

```sh
mkdir -p scratch
target/x86_64-unknown-linux-gnu/release/zeile --scene live_notes --snap scratch/live_notes.png --size 1280x800
magick scratch/live_notes.png -resize '1920x>' -quality 91 site/public/assets/v08/live_notes.webp
```

Cloudflare serves files under `/assets/` with a one-year immutable cache policy. Use a fresh directory for each release that changes the images. Update the HTML, gallery in `site.js`, link checker and README to match. Keep old URLs available for shared links. The Bricolage Grotesque and JetBrains Mono licenses live beside the [font files](public/assets/fonts/).

## Check compatibility and package contents

Run `scripts/check-upgrades /path/to/zeile` with the historical release tags in your checkout.
After downloading the three draft archives into a directory, run
`scripts/check-release-resources /path/to/downloads 1.8.0 --revision HEAD` from the repository root.
This check needs Python 3.11 or later. It compares each shared file with the release commit.
The app icon, Linux launcher and binaries are platform specific. Check signatures and checksums separately.

## Publish the release and site

Use a GitHub draft to assemble all three archives from the same commit. On Apple Silicon, run `ZEILE_BUILD=1 scripts/release --notarize` from a clean checkout. Check the stapled app and the standalone CLI, then upload the zip, tarball and `appcast.xml` to the draft. A signed dry run alone is insufficient for publication.

The Mac build uses a dedicated Sparkle signing key in the login Keychain under `com.niklasheer.zeile`. Zeile 1.4.0 was the first release to use this key. Both the bundle build and the feed verifier require its public key in `packaging/sparkle-public-key.txt`. If the Keychain entry disappears, stop and restore it from a secure backup. Never put the private key in Git or a workflow.

Run `scripts/check-macos build/Zeile.app` on the Mac. On Linux, run `scripts/check-appcast /path/to/downloads 1.8.0` with OpenSSL 3 to verify the final zip against the feed. Keep the appcast in every stable release. The app reads it from the GitHub latest release URL.

Download the Mac files from the draft, compare their SHA-256 digests with the Mac build and combine them with the Linux digest in `SHA256SUMS`. Upload that file and the Linux tarball. Check the draft contents against the build outputs before pushing the annotated version tag and publishing. Download all five files again into an empty folder and run `sha256sum -c SHA256SUMS` before updating the site.

From this directory, review the hostname and authenticate Wrangler with the account that manages the zone. Wrangler checks the generated docs, release links and registry before uploading. Set `COUNTER_SERVICE` to the name of the private Worker that exposes `ZeileMetrics`. The second Wrangler command publishes to production.

```sh
node config.mjs
npx --yes wrangler@4.173.1 deploy --dry-run -c .wrangler/production.json
npx --yes wrangler@4.173.1 deploy -c .wrangler/production.json
node verify.mjs
```

Check the homepage, `/docs/`, all three downloads and the checksums and a missing URL. Test the retry limit, gallery and guide search on a phone and desktop. If a deployment fails those checks, inspect `wrangler deployments list` and use `wrangler rollback` with the previous good version ID.

## Check links and counters

Run `node verify.mjs` from this directory after publishing. Compare both registry responses with the local build. Open [the old studio link](https://zeile.nheer.com/#studio) and check that the browser lands on the plugin builder. To restore the old site, disable only the Zeile redirect rule in the nheer.com zone. Keep both Worker domains attached.

The homepage counts each action once per page load through a private service binding. Deploy the receiver before adding events. Only fixed action names cross the binding. The counter has no access to the plugin text or local report. Test with `npm test` after building the docs. Block `/_events/*` and check that changing the layout and saving a plugin still work.

## Update the environment downloads

After changing a preset or one of its bundled plugins, rebuild Zeile and run
`scripts/export-environments target/release/zeile site/public/environments` from the repository root.
The script uses a temporary home, previews each download and checks that a second import cannot overwrite it.
Run `python3 site/check.py` to compare the exported files with their sources.

## Check the film

The player at [watch](https://zeile.nheer.io/watch/) uses a local MP4, English WebVTT captions and the chapter links in the guides. Keep the web copy under 25 MiB. The full 1080p YouTube upload stays in the separate film project. Use a new asset directory when you replace the film, and update the route in [wrangler.jsonc](wrangler.jsonc) and the film path and size in [film.js](film.js).

The live static asset returned the entire film for a two-byte request. [film.js](film.js) handles that case so browsers can seek to a chapter. After deployment, run the following request and check for HTTP 206 and a Content-Range starting with `bytes 0-1/`.

```sh
curl -sS -D - -o /dev/null -r 0-1 https://zeile.nheer.io/assets/film-v1/why-i-built-zeile.mp4
```


## Verify managed packages

The [tap](https://github.com/niklas-heer/homebrew-tap/actions/workflows/zeile.yml) and [Arch repository](https://github.com/niklas-heer/arch-repo/actions/workflows/zeile.yml) check the latest stable release hourly. Trigger both Zeile workflows after publishing to run them immediately. Confirm that the Homebrew formula and cask pass their install checks and that the signed Arch database lists the new version. These workflows use the permissions of their own repositories.
