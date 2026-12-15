#!/bin/sh
set -eu

repo_root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
source_app="$repo_root/build/Chat.app"
install_dir="${CHAT_INSTALL_DIR:-/Applications}"
destination="$install_dir/Chat.app"

usage() {
  cat <<USAGE
Usage: $(basename "$0") [--choose-identity] [--no-cli]

Builds Chat.app, signs it and installs it to \$CHAT_INSTALL_DIR (default /Applications).

  --choose-identity  List the code-signing identities in your keychain and pick
                     the one to sign with. The choice is saved to
                     .signing-identity and reused by later builds.
  --no-cli           Don't install the `chat` command (see below).
  -h, --help         Show this help.

Also installs the `chat` command (like VS Code's `code`) to \$CHAT_BIN_DIR
(default ~/.local/bin), so `chat .` opens the current folder in Chat.

\$CHAT_SIGN_IDENTITY, if set, overrides the saved choice. With neither, the build
signs with the first Developer ID or Apple Development certificate it finds.
USAGE
}

choose_identity=false
install_cli=true
for arg in "$@"; do
  case "$arg" in
    --choose-identity) choose_identity=true ;;
    --no-cli) install_cli=false ;;
    -h|--help) usage; exit 0 ;;
    *) printf 'Unknown option: %s\n\n' "$arg" >&2; usage >&2; exit 1 ;;
  esac
done

if [ "$(uname -s)" = "Linux" ]; then
  # No bundle or signing here: the release binary goes to a data directory,
  # with a desktop entry and icon so it shows up in the launcher.
  install_dir="${CHAT_INSTALL_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/chat}"
  apps_dir="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
  icon_dir="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/512x512/apps"
  (cd "$repo_root" && cargo build --profile quick --locked)
  mkdir -p "$install_dir" "$apps_dir" "$icon_dir"
  # Replace by rename: a running Chat keeps its old file, so this works while it runs.
  cp "$repo_root/target/quick/chat" "$install_dir/chat.new"
  mv -f "$install_dir/chat.new" "$install_dir/chat"
  cp "$repo_root/assets/icon/AppIcon.png" "$icon_dir/chat.png"
  cat > "$apps_dir/chat.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Chat
Exec=$install_dir/chat
Icon=chat
Terminal=false
Categories=Development;
StartupWMClass=chat
DESKTOP
  printf 'Installed %s/chat\n' "$install_dir"
  exit 0
fi

if [ "$(uname -s)" != "Darwin" ]; then
  printf 'Chat can only be installed as an app on macOS or Linux.\n' >&2
  exit 1
fi

# Prints the team (OU) and organisation (O) of the certificate with SHA-1 $1,
# since two identities can share a name across teams.
certificate_team() {
  security find-certificate -a -Z -p 2>/dev/null \
    | awk -v h="$1" '/^SHA-1 hash:/ { p = ($3 == h); next } p { print } p && /-----END/ { exit }' \
    | openssl x509 -noout -subject -nameopt sep_multiline,utf8 2>/dev/null \
    | awk -F= '/^ *OU=/ { ou = $2 } /^ *O=/ { o = $2 } END { if (ou != "") printf "team %s%s", ou, (o != "" ? ", " o : "") }'
}

pick_identity() {
  list=$(security find-identity -v -p codesigning 2>/dev/null \
    | sed -n 's/^ *[0-9][0-9]*) \([0-9A-F]\{40\}\) "\(.*\)"$/\1 \2/p')
  if [ -z "$list" ]; then
    printf 'No code-signing identities found in your keychain; the app will be signed ad hoc.\n' >&2
    return
  fi
  current=""
  [ -f "$repo_root/.signing-identity" ] && current=$(tr -d '[:space:]' < "$repo_root/.signing-identity")
  printf 'Code-signing identities:\n'
  count=0
  while IFS= read -r line; do
    count=$((count + 1))
    hash=${line%% *}
    name=${line#* }
    team=$(certificate_team "$hash")
    marker=""
    [ "$hash" = "$current" ] && marker=" (current)"
    printf '  %d) %s%s\n     %s%s\n' "$count" "$name" "$marker" "$hash" "${team:+  [$team]}"
  done <<EOF_LIST
$list
EOF_LIST
  while :; do
    printf 'Sign with [1-%d]: ' "$count"
    read -r choice < /dev/tty || exit 1
    case "$choice" in
      ''|*[!0-9]*) ;;
      *) [ "$choice" -ge 1 ] && [ "$choice" -le "$count" ] && break ;;
    esac
    printf 'Enter a number between 1 and %d.\n' "$count"
  done
  chosen=$(printf '%s\n' "$list" | sed -n "${choice}p")
  printf '%s\n' "${chosen%% *}" > "$repo_root/.signing-identity"
  printf 'Saved %s; later builds will sign with it.\n' "${chosen#* }"
}

if $choose_identity; then
  pick_identity
fi

"$repo_root/scripts/build-app.sh"

if [ ! -d "$install_dir" ]; then
  if ! mkdir -p "$install_dir" 2>/dev/null; then
    printf 'Creating %s requires administrator access.\n' "$install_dir"
    sudo mkdir -p "$install_dir"
  fi
fi

if [ -w "$install_dir" ] && { [ ! -e "$destination" ] || [ -w "$destination" ]; }; then
  ditto "$source_app" "$destination"
else
  printf 'Installing to %s requires administrator access.\n' "$install_dir"
  sudo ditto "$source_app" "$destination"
fi

codesign --verify --deep --strict "$destination"
printf 'Installed %s\n' "$destination"

if $install_cli; then
  bin_dir="${CHAT_BIN_DIR:-$HOME/.local/bin}"
  mkdir -p "$bin_dir"
  cp "$repo_root/scripts/chat" "$bin_dir/chat"
  chmod +x "$bin_dir/chat"
  printf 'Installed the chat command to %s/chat\n' "$bin_dir"
  case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) printf 'Add %s to your PATH to use `chat .` (e.g. in ~/.zshrc: export PATH="%s:$PATH")\n' "$bin_dir" "$bin_dir" ;;
  esac
fi
