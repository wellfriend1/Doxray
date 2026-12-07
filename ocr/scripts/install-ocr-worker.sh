#!/usr/bin/env bash
# Installs the Rust OCR job worker (services/wellfriend-ocr-rs, plan §11.1
# item 4) from a binary built for this release.
#
#   WELLFRIEND_REPO_ROOT=/root/wellfriend bash scripts/install-ocr-worker.sh \
#     --binary /path/to/wellfriend-ocr-worker --commit <40-hex sha>
#
# - Identity: the wellfriend-ocr system user, in wellfriend-envelope-clients
#   (the envelope key service socket's group).
# - Binary: /usr/local/libexec/wellfriend-ocr/<sha>/, switched by the
#   `current` symlink, so the previous release stays for a rollback.
# - Environment: ocr-worker.shared.env is rewritten from the core's
#   core.shared.env on every run (database, object store, envelope key
#   service); ocr-worker.env holds the OCR settings and is created once, off.
# - Unit: infra/ocr/systemd/wellfriend-ocr-worker.service. While
#   WELLFRIEND_OCR_ENABLED is off the worker exits 0 at once.
# Idempotent.
set -Eeuo pipefail

die() { echo "REFUSING: $*" >&2; exit "${2:-90}"; }
[[ "$(id -u)" -eq 0 ]] || die "OCR worker installation requires root" 90

REPO_ROOT="${WELLFRIEND_REPO_ROOT:-}"
[[ -n "$REPO_ROOT" && -d "$REPO_ROOT" && "$REPO_ROOT" =~ ^/[A-Za-z0-9._/-]+$ ]] ||
  die "WELLFRIEND_REPO_ROOT must name the deployed checkout" 91

binary=""
commit=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary) binary="${2:-}"; shift 2 ;;
    --commit) commit="${2:-}"; shift 2 ;;
    *) die "unknown argument: $1" 2 ;;
  esac
done
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || die "--commit must be a full commit sha" 2
[[ -f "$binary" && ! -L "$binary" && -x "$binary" ]] || die "--binary must be an executable regular file" 2

unit_source="$REPO_ROOT/infra/ocr/systemd/wellfriend-ocr-worker.service"
[[ -f "$unit_source" && ! -L "$unit_source" ]] || die "unit source is missing: $unit_source" 92
core_shared="/etc/wellfriend/core-rs/core.shared.env"
[[ -s "$core_shared" ]] || die "the core environment is missing: $core_shared; install the Rust core first" 93
getent group wellfriend-envelope-clients >/dev/null ||
  die "the wellfriend-envelope-clients group does not exist; install the envelope key service first" 93

user=wellfriend-ocr
if ! id "$user" >/dev/null 2>&1; then
  useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin "$user"
fi
usermod -a -G wellfriend-envelope-clients "$user"

release_root=/usr/local/libexec/wellfriend-ocr
install -d -m 0755 -o root -g root "$release_root" "$release_root/$commit"
install -m 0755 -o root -g root "$binary" "$release_root/$commit/wellfriend-ocr-worker.tmp"
mv -f "$release_root/$commit/wellfriend-ocr-worker.tmp" "$release_root/$commit/wellfriend-ocr-worker"
ln -sfn "$commit" "$release_root/current.tmp"
mv -T -f "$release_root/current.tmp" "$release_root/current"
# Keep the three newest releases.
find "$release_root" -mindepth 1 -maxdepth 1 -type d -regextype posix-extended -regex '.*/[0-9a-f]{40}' -printf '%T@ %p\n' |
  sort -rn | tail -n +4 | cut -d' ' -f2- | while read -r old; do
    [[ "$(readlink -f "$release_root/current")" == "$old" ]] || rm -rf -- "$old"
  done

config_root=/etc/wellfriend-ocr
install -d -m 0750 -o root -g "$user" "$config_root"
shared_tmp="$(mktemp "$config_root/.ocr-worker.shared.env.XXXXXX")"
{
  echo "# Written by scripts/install-ocr-worker.sh from $core_shared; do not edit."
  grep -E '^(DATABASE_URL|WELLFRIEND_OBJECT_STORAGE_[A-Z0-9_]+|WELLFRIEND_ENVELOPE_KEY_SERVICE_[A-Z0-9_]+)=' "$core_shared" || true
} >"$shared_tmp"
grep -q '^DATABASE_URL=' "$shared_tmp" || { rm -f -- "$shared_tmp"; die "the core environment has no DATABASE_URL" 93; }
chown "$user:$user" "$shared_tmp"
chmod 0600 "$shared_tmp"
mv -f "$shared_tmp" "$config_root/ocr-worker.shared.env"
if [[ ! -e "$config_root/ocr-worker.env" ]]; then
  install -m 0600 -o "$user" -g "$user" /dev/null "$config_root/ocr-worker.env"
  printf '%s\n' \
    "# OCR settings (infra/ocr/ocr-worker.env.example). Off until the operator enables it." \
    "WELLFRIEND_OCR_ENABLED=false" \
    "WELLFRIEND_OCR_ENGINE=anthropic" \
    "WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE=$config_root/provider-key" >"$config_root/ocr-worker.env"
  # QF-9311: OpenRouter models (Admin registry) read their own key file; a fresh install names it when it is there.
  if [[ -e "$config_root/openrouter-key" ]]; then
    printf '%s
' "WELLFRIEND_OCR_OPENROUTER_API_KEY_FILE=$config_root/openrouter-key" >>"$config_root/ocr-worker.env"
  fi
fi

install -m 0644 -o root -g root "$unit_source" /etc/systemd/system/wellfriend-ocr-worker.service
systemd-analyze verify /etc/systemd/system/wellfriend-ocr-worker.service ||
  die "the rendered OCR worker unit failed systemd verification" 99
systemctl daemon-reload
systemctl enable wellfriend-ocr-worker.service >/dev/null
systemctl restart wellfriend-ocr-worker.service

enabled="$(sed -n 's/^WELLFRIEND_OCR_ENABLED=//p' "$config_root/ocr-worker.env" | tail -n 1 | tr -d '"[:space:]' | tr '[:upper:]' '[:lower:]')"
case "$enabled" in
  true|on|1|yes)
    sleep 5
    systemctl is-active --quiet wellfriend-ocr-worker.service ||
      die "the OCR worker is enabled but not running; see journalctl -u wellfriend-ocr-worker" 99
    echo "OCR_WORKER_INSTALLED commit=$commit state=running"
    ;;
  *) echo "OCR_WORKER_INSTALLED commit=$commit state=off" ;;
esac
