#!/usr/bin/env bash
set -euo pipefail

# ClawTree installer
# Usage: curl -fsSL https://raw.githubusercontent.com/Sorrer/ClawTree/main/install.sh | bash
# Pin a version: curl -fsSL https://raw.githubusercontent.com/Sorrer/ClawTree/main/install.sh | bash -s -- v0.1.0

REPO="Sorrer/ClawTree"
BINARY_NAME="clawtree"
INSTALL_DIR="${CLAWTREE_INSTALL_DIR:-$HOME/.local/bin}"

# Auth token, only needed for private forks — accepts GITHUB_TOKEN or GH_TOKEN
AUTH_TOKEN="${GITHUB_TOKEN:-${GH_TOKEN:-}}"

info()  { printf '\033[1;34m[info]\033[0m  %s\n' "$*"; }
warn()  { printf '\033[1;33m[warn]\033[0m  %s\n' "$*"; }
error() { printf '\033[1;31m[error]\033[0m %s\n' "$*" >&2; exit 1; }

detect_platform() {
    local os arch

    os="$(uname -s)"
    arch="$(uname -m)"

    case "$os" in
        Linux)  os="linux-musl" ;;
        Darwin) os="apple-darwin" ;;
        *)      error "Unsupported OS: $os" ;;
    esac

    case "$arch" in
        x86_64|amd64)   arch="x86_64" ;;
        aarch64|arm64)  arch="aarch64" ;;
        *)              error "Unsupported architecture: $arch" ;;
    esac

    echo "${arch}-${os}"
}

# curl against the GitHub API, sending the token if there is one. (Not an
# array of optional arguments: expanding an empty array under `set -u` is an
# error in bash 3.2, which is what macOS ships.)
api_curl() {
    if [ -n "$AUTH_TOKEN" ]; then
        curl -fsSL -H "Authorization: token ${AUTH_TOKEN}" "$@"
    else
        curl -fsSL "$@"
    fi
}

get_release_tag() {
    local tag="${1:-latest}" url

    if [ "$tag" != "latest" ]; then
        echo "$tag"
        return
    fi

    # github.com redirects /releases/latest to /releases/tag/<tag>. Unlike the
    # API this has no 60-requests-an-hour limit and needs no token.
    tag=""
    url="$(curl -fsSLI -o /dev/null -w '%{url_effective}' \
        "https://github.com/${REPO}/releases/latest" 2>/dev/null)" || url=""
    case "$url" in
        */releases/tag/?*) tag="${url##*/releases/tag/}" ;;
    esac

    # Private forks: only the API, with a token, can see the releases.
    if [ -z "$tag" ]; then
        tag="$(api_curl "https://api.github.com/repos/${REPO}/releases/latest" \
            | grep '"tag_name"' | head -1 | cut -d'"' -f4)" || tag=""
    fi

    if [ -z "$tag" ]; then
        error "Couldn't look up the latest release of ${REPO} (see any curl error above).
  Check your connection, or pick a version from https://github.com/${REPO}/releases
  and pass it: curl ... | bash -s -- v0.1.0"
    fi

    echo "$tag"
}

download_and_install() {
    local platform="$1"
    local tag="$2"
    local archive="${BINARY_NAME}-${platform}.tar.gz"

    tmpdir="$(mktemp -d)"
    trap 'rm -rf "$tmpdir"' EXIT

    info "Downloading ${BINARY_NAME} ${tag} for ${platform}..."

    # Public repo: download directly from the release URL. Tried first even
    # with a token set, since an expired one would make the API refuse.
    local url="https://github.com/${REPO}/releases/download/${tag}/${archive}"
    if curl -fSL --progress-bar -o "${tmpdir}/${archive}" "$url"; then
        :
    elif [ -n "$AUTH_TOKEN" ]; then
        info "Direct download failed; trying the GitHub API with your token..."
        # Private repo: must use the API to download release assets.
        # The direct github.com download URL returns 404 for private repos
        # even with a token, because it expects browser session auth.
        local release_json asset_url
        release_json="$(api_curl \
            "https://api.github.com/repos/${REPO}/releases/tags/${tag}")" \
            || error "Failed to fetch release info for tag '${tag}'."

        # Extract the API asset URL whose neighbouring "name" matches our archive.
        # In the GitHub JSON each asset has "url" immediately before "name".
        asset_url="$(printf '%s' "$release_json" \
            | grep -E '"(url|name)"' \
            | grep -B1 "\"${archive}\"" \
            | grep '"url"' \
            | head -1 \
            | sed 's/.*"url": *"//;s/".*//')"

        if [ -z "$asset_url" ]; then
            error "Could not find asset '${archive}' in release '${tag}'.
  Check that a release artifact exists for platform '${platform}'."
        fi

        if ! api_curl -H "Accept: application/octet-stream" -o "${tmpdir}/${archive}" "$asset_url"; then
            error "Download failed for asset '${archive}' from release '${tag}'."
        fi
    else
        error "Download failed. Check that a release exists for tag '${tag}' and platform '${platform}'.
  URL: ${url}"
    fi

    info "Extracting..."
    tar xzf "${tmpdir}/${archive}" -C "$tmpdir"

    mkdir -p "$INSTALL_DIR"
    mv "${tmpdir}/${BINARY_NAME}" "${INSTALL_DIR}/${BINARY_NAME}"
    chmod +x "${INSTALL_DIR}/${BINARY_NAME}"

    info "Installed to ${INSTALL_DIR}/${BINARY_NAME}"
}

ensure_path() {
    # Check if INSTALL_DIR is already in PATH
    case ":$PATH:" in
        *":${INSTALL_DIR}:"*) return ;;
    esac

    local line="export PATH=\"${INSTALL_DIR}:\$PATH\""
    local patched=false

    # Bash
    for rc in "$HOME/.bashrc" "$HOME/.bash_profile"; do
        if [ -f "$rc" ]; then
            if ! grep -qF "$INSTALL_DIR" "$rc" 2>/dev/null; then
                printf '\n# Added by ClawTree installer\n%s\n' "$line" >> "$rc"
                info "Added ${INSTALL_DIR} to PATH in ${rc}"
                patched=true
            fi
            break
        fi
    done

    # Zsh
    if [ -f "$HOME/.zshrc" ]; then
        if ! grep -qF "$INSTALL_DIR" "$HOME/.zshrc" 2>/dev/null; then
            printf '\n# Added by ClawTree installer\n%s\n' "$line" >> "$HOME/.zshrc"
            info "Added ${INSTALL_DIR} to PATH in ~/.zshrc"
            patched=true
        fi
    fi

    # Fish
    local fish_conf="$HOME/.config/fish/conf.d/clawtree.fish"
    if [ -d "$HOME/.config/fish" ]; then
        mkdir -p "$HOME/.config/fish/conf.d"
        if [ ! -f "$fish_conf" ]; then
            echo "fish_add_path ${INSTALL_DIR}" > "$fish_conf"
            info "Added ${INSTALL_DIR} to PATH in ${fish_conf}"
            patched=true
        fi
    fi

    # Generic fallback: .profile
    if [ "$patched" = false ]; then
        if [ -f "$HOME/.profile" ]; then
            if ! grep -qF "$INSTALL_DIR" "$HOME/.profile" 2>/dev/null; then
                printf '\n# Added by ClawTree installer\n%s\n' "$line" >> "$HOME/.profile"
                info "Added ${INSTALL_DIR} to PATH in ~/.profile"
                patched=true
            fi
        fi
    fi

    if [ "$patched" = true ]; then
        warn "Restart your shell or run: source ~/.bashrc (or equivalent) to update PATH"
    fi
}

main() {
    info "ClawTree installer"
    echo

    local platform tag
    platform="$(detect_platform)"
    tag="$(get_release_tag "$@")"

    info "Platform: ${platform}"
    info "Release:  ${tag}"
    echo

    download_and_install "$platform" "$tag"
    ensure_path

    echo
    info "Done! cd into your project and run 'clawtree' to get started."

    # Check for required dependencies
    local missing=()
    command -v git   >/dev/null 2>&1 || missing+=("git")
    command -v tmux  >/dev/null 2>&1 || missing+=("tmux")
    command -v claude >/dev/null 2>&1 || missing+=("claude (Claude Code CLI)")

    if [ ${#missing[@]} -gt 0 ]; then
        echo
        warn "Missing dependencies: ${missing[*]}"
        warn "ClawTree requires these to run. Please install them before using clawtree."
    fi
}

main "$@"
