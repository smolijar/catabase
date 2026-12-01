#!/bin/sh
# Install the latest Catabase release on macOS or Linux.
set -eu

release_base=https://github.com/smolijar/catabase/releases

fail() { printf 'Catabase: %s\n' "$*" >&2; exit 1; }

usage() {
  printf '%s\n' 'Usage: sh install.sh [--dir /absolute/install/directory]' \
    'macOS: installs Catabase.app into /Applications.' \
    'Linux x86_64: installs the AppImage as $HOME/.local/bin/catabase.' \
    'Run as your normal user.'
}

require_utilities() {
  for utility in "$@"; do
    command -v "$utility" >/dev/null 2>&1 || fail "Missing utility: $utility"
  done
}

ensure_closed() {
  if pgrep -x catabase >/dev/null 2>&1; then
    fail 'Quit Catabase before installing; your saved workspace will be preserved.'
  else
    process_status=$?
    [ "$process_status" -eq 1 ] || fail 'Could not check whether Catabase is running.'
  fi
}

curl_release() {
  curl --disable --fail --silent --show-error --location \
    --proto '=https' --proto-redir '=https' --connect-timeout 15 --retry 2 "$@"
}

resolve_release() {
  printf 'Finding the latest Catabase release…\n'
  release_url=$(curl_release --head --max-time 60 \
    --output /dev/null --write-out '%{url_effective}' "$release_base/latest") \
    || fail 'No downloadable release was found. See https://github.com/smolijar/catabase/releases.'
  # Pin both downloads to this release; a newer publication cannot mix assets.
  case "$release_url" in "$release_base/tag/"*) release_tag=${release_url#"$release_base/tag/"} ;; *) fail 'Unexpected release URL.' ;; esac
  case "$release_tag" in ''|*[!v0-9.]*) fail 'Unexpected release version.' ;; esac
  printf '%s\n' "$release_tag" | awk '/^v[0-9]+\.[0-9]+\.[0-9]+$/ { valid=1 } END { exit !valid }' \
    || fail 'Unexpected release version.'
}

prepare_stage() {
  mkdir -p "$install_dir" || fail "Cannot create $install_dir. $directory_help"
  [ -w "$install_dir" ] || fail "Cannot write to $install_dir. $directory_help"
  lock=$install_dir/.catabase-install.lock
  mkdir "$lock" 2>/dev/null || fail "Another installer may be running. If none is running, remove $lock and retry."
  stage=$(mktemp -d "$install_dir/.catabase-install.XXXXXXXX") || {
    rmdir "$lock"
    fail 'Cannot create a staging directory.'
  }
  installed=false
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' HUP TERM
}

cleanup() {
  cleanup_status=$?
  trap - EXIT HUP INT TERM
  if [ "$installed" = false ] && [ -d "$stage/previous.app" ]; then
    if [ ! -e "$target" ] && mv "$stage/previous.app" "$target"; then
      printf 'Restored the previous Catabase installation.\n' >&2
    else
      printf 'Previous installation retained at %s/previous.app\n' "$stage" >&2
      exit 1
    fi
  fi
  rm -rf "$stage"
  rmdir "$lock"
  exit "$cleanup_status"
}

download_verified_asset() {
  asset=$1
  printf 'Downloading Catabase %s…\n' "$release_tag"
  for download in "$asset" SHA256SUMS; do
    curl_release --max-time 600 \
      --output "$stage/$download" "$release_base/download/$release_tag/$download" \
      || fail "Could not download $download. The existing installation has not changed."
  done
  expected=$(awk -v name="$asset" '
    $2 == name || $2 == "./" name || $2 == "*" name || $2 == "*./" name {
      if (length($1) != 64 || $1 ~ /[^0-9a-fA-F]/) exit 1
      hash=$1; count++
    }
    END { if (count != 1) exit 1; print tolower(hash) }
  ' "$stage/SHA256SUMS") || fail "The release checksum for $asset is missing or invalid."
  if [ "$platform" = Darwin ]; then
    actual=$(shasum -a 256 < "$stage/$asset") || fail "Could not hash $asset."
  else
    actual=$(sha256sum < "$stage/$asset") || fail "Could not hash $asset."
  fi
  [ "${actual%%[[:space:]]*}" = "$expected" ] || fail 'Download checksum mismatch. Nothing was installed.'
}

install_macos() {
  if [ -e "$target" ]; then
    [ -d "$target" ] || fail 'The destination exists and is not an application directory.'
    [ "$(plutil -extract CFBundleIdentifier raw -o - "$target/Contents/Info.plist" 2>/dev/null)" = com.catabase.app ] \
      || fail 'The destination is not a Catabase application.'
  fi

  archive=Catabase-macos-universal.app.zip
  download_verified_asset "$archive"
  unzip -Z1 "$stage/$archive" > "$stage/archive-files" || fail 'Cannot read the application archive.'
  awk '
    /^\// || /(^|\/)\.\.(\/|$)/ || /\\/ { exit 1 }
    !/^Catabase\.app(\/|$)/ && !/^__MACOSX(\/|$)/ { exit 1 }
    END { if (NR == 0) exit 1 }
  ' "$stage/archive-files" || fail 'The archive contains unexpected paths.'
  mkdir "$stage/unpacked"
  ditto -x -k "$stage/$archive" "$stage/unpacked" || fail 'Could not unpack the application.'
  candidate=$stage/unpacked/Catabase.app
  [ -d "$candidate" ] && [ ! -L "$candidate" ] || fail 'The archive does not contain Catabase.app.'
  plist=$candidate/Contents/Info.plist
  [ "$(plutil -extract CFBundleIdentifier raw -o - "$plist")" = com.catabase.app ] || fail 'Unexpected application identifier.'
  [ "$(plutil -extract CFBundleExecutable raw -o - "$plist")" = catabase ] || fail 'Unexpected application executable.'
  [ "$(plutil -extract CFBundleShortVersionString raw -o - "$plist")" = "${release_tag#v}" ] || fail 'The app version does not match the release.'
  executable=$candidate/Contents/MacOS/catabase
  [ -f "$executable" ] && [ -x "$executable" ] && [ ! -L "$executable" ] || fail 'The application executable is missing.'
  # `lipo` needs developer tools on some Macs; `file` ships with the OS.
  file -b "$executable" | awk '/Mach-O universal binary/ && /arm64/ && /x86_64/ { valid=1 } END { exit !valid }' \
    || fail 'The app does not contain both Apple Silicon and Intel binaries.'
  codesign --verify --deep --strict "$candidate" || fail 'Application signature verification failed.'

  ensure_closed
  if [ -e "$target" ]; then mv "$target" "$stage/previous.app" || fail 'Could not move the previous installation.'; fi
  mv "$candidate" "$target" || fail 'Could not install the new app.'
  installed=true
  printf '\nInstalled Catabase %s at %s\n' "${release_tag#v}" "$target"
  printf '%s\n' 'Open Catabase from that folder. Saved connections, tabs and history are kept.' \
    'Releases without Apple notarization may be blocked by macOS. This installer does not change Gatekeeper settings.'
}

is_appimage() {
  # A type 2 AppImage stores the bytes "AI\x02" at offset 8.
  [ -f "$1" ] && [ "$(od -A n -j 8 -N 3 -t x1 "$1" | tr -d '[:space:]')" = 414902 ]
}

install_linux() {
  if [ -e "$target" ] && ! is_appimage "$target"; then
    fail "The destination already contains a file other than an AppImage. $directory_help"
  fi

  image=Catabase-linux-x86_64.AppImage
  download_verified_asset "$image"
  is_appimage "$stage/$image" || fail 'The downloaded asset is not an AppImage.'
  chmod 755 "$stage/$image" || fail 'Could not make the AppImage executable.'
  ensure_closed
  mv -fT "$stage/$image" "$target" || fail 'Could not install the new AppImage.'
  printf '\nInstalled Catabase %s at %s\n' "${release_tag#v}" "$target"
  printf '%s\n' 'Run the installed executable to open Catabase.'
}

main() {
  install_dir=
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --dir)
        [ "$#" -ge 2 ] || fail '--dir requires an absolute directory.'
        case "$2" in /*) install_dir=$2 ;; *) fail 'The installation directory must be absolute.' ;; esac
        shift 2
        ;;
      -h|--help) usage; return ;;
      *) usage >&2; fail "Unknown argument: $1" ;;
    esac
  done

  platform=$(uname -s)
  case "$platform:$(uname -m)" in
    Darwin:arm64|Darwin:x86_64)
      install_dir=${install_dir:-/Applications}
      target=$install_dir/Catabase.app
      directory_help='Use --dir "$HOME/Applications" or another writable folder.'
      require_utilities ditto plutil shasum codesign unzip file
      ;;
    Linux:x86_64)
      install_dir=${install_dir:-"${HOME:?Set HOME or provide --dir}/.local/bin"}
      target=$install_dir/catabase
      directory_help='Use --dir with a writable absolute directory.'
      require_utilities sha256sum od
      ;;
    Darwin:*) fail 'Catabase requires Apple Silicon or Intel.' ;;
    Linux:*) fail 'The Linux release requires x86_64.' ;;
    MINGW*|MSYS*|CYGWIN*) fail 'Use the Catabase Windows installer in PowerShell. See https://github.com/smolijar/catabase#install.' ;;
    *) fail 'This installer supports macOS and Linux.' ;;
  esac
  case "$install_dir" in /*) ;; *) fail 'The installation directory must be absolute.' ;; esac
  require_utilities curl pgrep awk mktemp
  [ "$(id -u)" -ne 0 ] || fail 'Run this installer as your normal user, without sudo.'
  ensure_closed

  if [ -d "$install_dir" ] && [ ! -w "$install_dir" ]; then
    fail "Cannot write to $install_dir. $directory_help"
  fi
  resolve_release
  prepare_stage
  [ ! -L "$target" ] || fail 'The destination is a symbolic link; choose another installation directory.'

  case "$platform" in
    Darwin) install_macos ;;
    Linux) install_linux ;;
  esac
}

main "$@"
