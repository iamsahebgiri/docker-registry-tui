# docker-registry-tui

[![Release](https://github.com/iamsahebgiri/docker-registry-tui-/actions/workflows/release.yml/badge.svg)](https://github.com/iamsahebgiri/docker-registry-tui-/actions/workflows/release.yml)
[![Latest release](https://img.shields.io/github/v/release/iamsahebgiri/docker-registry-tui-)](https://github.com/iamsahebgiri/docker-registry-tui-/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A fast, minimal terminal UI for browsing any Docker / OCI registry. Browse repositories and tags, inspect images, and clean up old tags without leaving the terminal. It's a single binary, with no web server, database, or container to run.

![docker-registry-tui browsing mcr.microsoft.com](docs/screenshot.png)

## Features

- **Browse** every repository and tag, with size, creation date, digest and platform per tag
- **Inspect** an image: digest, media type, platforms, labels and the layer list with sizes and commands
- **Multi-arch aware**: OCI image indexes and Docker manifest lists, with attestation manifests filtered out
- **Filter** repositories and tags as you type
- **Delete** tags, with a warning when other tags share the same digest
- **Auth**: anonymous, Basic, and Bearer token (Docker Hub-style token servers, Harbor, GitLab, …)
- **Responsive**: registry calls run in the background, eight at a time, so the UI never blocks
- **Small**: a ~5 MB static binary for macOS, Linux and Windows

## Installation

### Prebuilt binaries

Download the archive for your platform from the [latest release](https://github.com/iamsahebgiri/docker-registry-tui-/releases/latest):

| Platform            | Archive                                     |
| ------------------- | ------------------------------------------- |
| macOS Apple Silicon | `docker-registry-tui-*-aarch64-apple-darwin.tar.gz`      |
| macOS Intel         | `docker-registry-tui-*-x86_64-apple-darwin.tar.gz`       |
| Linux x86_64        | `docker-registry-tui-*-x86_64-unknown-linux-musl.tar.gz` |
| Linux ARM64         | `docker-registry-tui-*-aarch64-unknown-linux-musl.tar.gz`|
| Windows x86_64      | `docker-registry-tui-*-x86_64-pc-windows-msvc.zip`       |

For example, on macOS Apple Silicon:

```sh
VERSION=v0.1.0
TARGET=aarch64-apple-darwin
curl -LO "https://github.com/iamsahebgiri/docker-registry-tui-/releases/download/$VERSION/docker-registry-tui-$VERSION-$TARGET.tar.gz"
tar xzf "docker-registry-tui-$VERSION-$TARGET.tar.gz"
sudo mv "docker-registry-tui-$VERSION-$TARGET/docker-registry-tui" /usr/local/bin/
```

Each release includes a `SHA256SUMS` file for verifying downloads.

### From source

Requires a recent stable [Rust toolchain](https://rustup.rs):

```sh
cargo install --git https://github.com/iamsahebgiri/docker-registry-tui-
```

## Usage

```sh
docker-registry-tui                          # http://localhost:5000
docker-registry-tui registry.example.com     # https, unless the host is localhost
docker-registry-tui -k https://10.0.0.5:5000 # accept a self-signed certificate
REGISTRY_USERNAME=me REGISTRY_PASSWORD=secret docker-registry-tui registry.example.com
```

### Configuration

| Setting                | Flag               | Environment variable |
| ---------------------- | ------------------ | -------------------- |
| Registry URL           | first argument     | `REGISTRY_URL`       |
| Username               | `-u`, `--user`     | `REGISTRY_USERNAME`  |
| Password               | `-p`, `--password` | `REGISTRY_PASSWORD`  |
| Skip TLS verification  | `-k`, `--insecure` |                      |

Prefer the `REGISTRY_PASSWORD` variable over `--password`, since command-line flags are visible to other users in `ps`.

### Keybindings

| Key               | Action                                    |
| ----------------- | ----------------------------------------- |
| `↑` `↓` / `j` `k` | Move; scroll in the details pane          |
| `g` / `G`         | Jump to top / bottom                      |
| `enter` / `→`     | Open repository / focus details           |
| `esc` / `←`       | Clear the filter, or go back a pane       |
| `tab`             | Next pane                                 |
| `/`               | Filter the focused list                   |
| `d`               | Delete the selected tag (asks to confirm) |
| `r`               | Refresh                                   |
| `q` / `ctrl-c`    | Quit                                      |

## Notes

- **Deleting tags.** The registry API deletes manifests, not tags, so every tag that points at the same digest is removed too; the confirm dialog lists them. The registry must run with `REGISTRY_STORAGE_DELETE_ENABLED=true`, and disk space is freed only after its garbage collector runs.
- **Multi-arch images.** Sizes and layers are shown for `linux/amd64`, or for the first platform when there is no amd64 image. The other platforms are listed in the details pane.
- **Catalog access.** The repository list comes from `/v2/_catalog`. Registries that disable the catalog (Docker Hub, for example) can't be browsed this way.
- **Layer commands** are shown as recorded in the image history, lightly trimmed. No Dockerfile is reconstructed.

## Development

```sh
git clone https://github.com/iamsahebgiri/docker-registry-tui-
cd docker-registry-tui-
cargo test
cargo run -- localhost:5000
```

For a throwaway registry to test against:

```sh
docker run -d --rm -p 5000:5000 -e REGISTRY_STORAGE_DELETE_ENABLED=true registry:2
docker pull alpine && docker tag alpine localhost:5000/alpine && docker push localhost:5000/alpine
```

The code is in four files:

| File              | Purpose                                         |
| ----------------- | ----------------------------------------------- |
| `src/registry.rs` | Registry HTTP API v2 client, auth, and its tests |
| `src/app.rs`      | App state and key handling                      |
| `src/ui.rs`       | Rendering with [ratatui](https://ratatui.rs)    |
| `src/main.rs`     | CLI options and the event loop                  |

### Releasing

Push a version tag. The [release workflow](.github/workflows/release.yml) tests, builds all platforms and publishes a GitHub release:

```sh
git tag v0.1.0
git push origin v0.1.0
```

## Contributing

Issues and pull requests are welcome. For larger changes, please open an issue first to discuss the idea. Before sending a PR, run:

```sh
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

[MIT](LICENSE)
