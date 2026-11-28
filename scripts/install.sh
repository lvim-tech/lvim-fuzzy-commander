#!/bin/sh
# Build lvim-fuzzy-commander and install it for the current user:
#   ~/.local/bin/lvim-fuzzy-commander         the binary (PREFIX overrides ~/.local)
#   ~/.local/bin/lvc                          a short name (symlink)
#   ~/.config/lvim-commander/themes/*.toml    the lvim themes, from an lvim-colorscheme checkout next to
#                                             this one (LVIM_COLORSCHEME=path); existing files are kept
set -e
cd "$(dirname "$0")/.."
prefix=${PREFIX:-$HOME/.local}
cargo build --release
mkdir -p "$prefix/bin"
install -m 755 "${CARGO_TARGET_DIR:-target}/release/lvim-fuzzy-commander" "$prefix/bin/lvim-fuzzy-commander"
ln -sf lvim-fuzzy-commander "$prefix/bin/lvc"
echo "installed: $prefix/bin/lvim-fuzzy-commander, $prefix/bin/lvc"
# the Material icons, shared with lvim-icons and lvim-fuzzy: written when missing there or older
"$prefix/bin/lvim-fuzzy-commander" --install-icons
themes=${XDG_CONFIG_HOME:-$HOME/.config}/lvim-commander/themes
src=${LVIM_COLORSCHEME:-../lvim-colorscheme}/extras/lvim_commander
if [ -d "$src" ]; then
    mkdir -p "$themes"
    n=0
    for f in "$src"/*.toml; do
        [ -e "$themes/$(basename "$f")" ] || { cp "$f" "$themes/"; n=$((n + 1)); }
    done
    echo "themes: $n added to $themes ($(ls "$themes" | wc -l) in all)"
else
    echo "themes: no lvim-colorscheme checkout at $src (LVIM_COLORSCHEME=path); lvim-fuzzy's themes are used"
fi
echo "for lvcd (cd to where you left it): eval \"\$(lvim-fuzzy-commander --zsh)\" in ~/.zshrc"
# the plugin host and the plugins lvc runs through (git, remote, devices, preview, open): fetched and built when missing
boot=../lvim-fuzzy-plugin/scripts/bootstrap.sh
if [ -f "$boot" ]; then
    sh "$boot" host git remote devices preview open
else
    tmp=$(mktemp) && curl -fsSL https://raw.githubusercontent.com/lvim-tech/lvim-fuzzy-plugin/main/scripts/bootstrap.sh -o "$tmp" || { echo "install: cannot fetch bootstrap.sh (no network?)" >&2; rm -f "$tmp"; exit 1; }
    rc=0; sh "$tmp" host git remote devices preview open || rc=$?; rm -f "$tmp"; [ "$rc" -eq 0 ] || exit "$rc"
fi
