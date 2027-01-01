#!/bin/sh
# Install the latest xc release into ~/.local/bin (or $XC_BIN_DIR).
#   curl -fsSL https://raw.githubusercontent.com/martastain/xc/main/install.sh | sh
set -eu

# Everything inside a function so a truncated download runs nothing.
main() {
    case "$(uname -sm)" in
        "Linux x86_64" | "Linux aarch64") ;;
        *) echo "xc: only x86_64 and aarch64 Linux binaries are released; use: cargo install --git https://github.com/martastain/xc" >&2; exit 1 ;;
    esac

    dir="${XC_BIN_DIR:-$HOME/.local/bin}"
    url=$(curl -fsSL https://api.github.com/repos/martastain/xc/releases/latest |
        sed -n 's/.*"browser_download_url": *"\([^"]*-'"$(uname -m)"'-linux\.tar\.gz\)".*/\1/p' | head -1)
    [ -n "$url" ] || { echo "xc: no release binary found" >&2; exit 1; }

    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    echo "Downloading $url"
    curl -fsSL "$url" | tar xz -C "$tmp" xc
    mkdir -p "$dir"
    # mv over the old binary is atomic and safe while xc is running
    install -m 755 "$tmp/xc" "$dir/xc.new" && mv "$dir/xc.new" "$dir/xc"
    echo "Installed $("$dir/xc" --version) to $dir/xc"

    case ":$PATH:" in
        *":$dir:"*) ;;
        *) echo "Note: $dir is not in your PATH" ;;
    esac
}

main
