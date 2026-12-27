# Runs as the desktop user under `bash -euo pipefail -c`, inside session.sh,
# with the command that runs Spectral as its arguments (`spectral`, or
# `flatpak run <app id>`). Starts PipeWire and WirePlumber with a test tone
# as the only input device, enables Spectral on it, and passes once the
# virtual mic is linked at both ends, stays idle while nothing records from
# it, delivers sound each time something does, and is the default source only
# while --system-default is on.

spectral=("$@")
tone=xtask-tone
mic=xtask-mic
logs=$HOME/logs

# A silent null source has no output ports, so nothing could link to it;
# audiotestsrc does, but the default configuration does not load it.
conf=$HOME/.config/pipewire/pipewire.conf.d
mkdir -p "$conf" "$logs"
cat >"$conf/xtask-tone.conf" <<EOF
context.spa-libs = {
  audiotestsrc = audiotestsrc/libspa-audiotestsrc
}
context.objects = [
  { factory = adapter
    args = {
      factory.name     = audiotestsrc
      node.name        = $tone
      node.description = $tone
      media.class      = Audio/Source
      object.linger    = true
    }
  }
]
EOF

pipewire >"$logs/pipewire.log" 2>&1 &

# fail <reason...>: ends the check, printing what it saw from the least to
# the most telling and the reasons last, since a failed step's report keeps
# only the end of the output.
fail() {
  local log
  for log in "$logs"/*.log; do
    echo "--- ${log##*/}"
    tail -n 10 "$log"
  done
  echo "--- links"
  pw-link -lI || true
  echo "--- status"
  "${spectral[@]}" status || true
  # The daemon logs into its runtime directory, which for a Flatpak is the
  # app's own under .flatpak.
  for log in "$XDG_RUNTIME_DIR"/spectral-daemon.log \
    "$XDG_RUNTIME_DIR"/.flatpak/*/xdg-run/spectral-daemon.log; do
    if [ -f "$log" ]; then
      echo "--- spectral-daemon.log"
      tail -n 10 "$log"
    fi
  done
  printf 'mic check: %s\n' "$@"
  exit 1
}

# wait_for <seconds> <what> <command...>: polls until the command succeeds.
wait_for() {
  local seconds=$1 what=$2
  shift 2
  local deadline=$((SECONDS + seconds))
  until "$@" >/dev/null 2>&1; do
    if ((SECONDS >= deadline)); then
      fail "no $what after ${seconds}s"
    fi
    sleep 0.2
  done
}

# WirePlumber publishes the default metadata, and configures the tone's
# ports, once it manages the graph.
session_manager_is_up() {
  pw-cli ls Metadata | grep -q 'metadata.name = "default"'
}
tone_has_ports() {
  pw-link -o | grep -q "^$tone:"
}

wait_for 10 "PipeWire socket" test -S "$XDG_RUNTIME_DIR/pipewire-0"
# WirePlumber exits rather than wait for the socket.
wireplumber >"$logs/wireplumber.log" 2>&1 &
wait_for 20 "session manager" session_manager_is_up
wait_for 10 "ports on $tone" tone_has_ports

id=$("${spectral[@]}" devices | awk -v name="$tone" '$3 == name { print $1 }') ||
  fail "\`devices\` failed"
if [ -z "$id" ]; then
  fail "\`devices\` does not list $tone"
fi
if ! "${spectral[@]}" enable --device "$id" --mic-name "$mic"; then
  fail "\`enable --device $id\` failed"
fi
# system_default <on|off>
system_default() {
  "${spectral[@]}" enable --system-default "$1" ||
    fail "\`enable --system-default $1\` failed"
}

# node_state <node>: running, idle or suspended, or nothing without the node.
node_state() {
  pw-cli info "$1" 2>/dev/null | sed -n 's/.*state: "\([a-z]*\)".*/\1/p' | head -n 1
}

mic_is_a_source() {
  pw-cli info "$mic" 2>/dev/null |
    grep 'media.class = "Audio/Source/Virtual"' >/dev/null
}

# links <from-node> <to-node>: the ids of the links from a port of one node
# to a port of the other; an empty name matches any node.
links() {
  pw-link -lI | awk -v from="$1" -v to="$2" '
      $2 !~ /^\|/ { port = $2; next }
      $2 == "|->" && (from == "" || index(port, from ":") == 1) \
                  && (to == "" || index($4, to ":") == 1) { print $1 }'
}
linked() {
  [ -n "$(links "$1" "$2")" ]
}
active_link() {
  local id
  for id in $(links "$1" "$2"); do
    pw-cli info "$id" | grep 'state: "active"' >/dev/null && return 0
  done
  return 1
}

is_default() {
  pw-metadata 0 default.audio.source | grep "\"name\":\"$1\"" >/dev/null
}

# Each judge collects in `failed` what does not hold yet. `default` names the
# node that has to be the default source.
#
# The tone has to reach "suspended", not just "idle": that is the session
# manager letting go of the device.
at_rest() {
  mic_is_a_source || failed+=("$mic is not an Audio/Source/Virtual node")
  linked "$tone" "" || failed+=("nothing is linked to $tone")
  linked "" "$mic" || failed+=("nothing is linked to $mic")
  is_default "$default" || failed+=("$default is not the default source")
  local state
  state=$(node_state "$mic")
  [[ $state == idle || $state == suspended ]] ||
    failed+=("$mic is ${state:-missing} with nothing recording from it")
  state=$(node_state "$tone")
  [[ $state == suspended ]] ||
    failed+=("$tone is ${state:-missing}, not released, with nothing recording from $mic")
}
in_use() {
  [[ $(node_state "$mic") == running ]] ||
    failed+=("$mic is not running while something records from it")
  active_link "$tone" "" || failed+=("nothing reads $tone through an active link")
  active_link "" "$mic" || failed+=("nothing feeds $mic through an active link")
}

# await <seconds> <judge>: polls until the judge has nothing to report.
await() {
  local deadline=$((SECONDS + $1))
  while true; do
    failed=()
    "$2"
    if ((${#failed[@]} == 0)); then
      return
    fi
    if ((SECONDS >= deadline)); then
      fail "${failed[@]}"
    fi
    sleep 0.5
  done
}

# record <file>: records two seconds from the mic, as an app would.
record() {
  pw-record --target "$mic" --rate 48000 --channels 1 --format s16 "$1" \
    >"$logs/pw-record.log" 2>&1 &
  local recorder=$!
  await 10 in_use
  sleep 2
  kill "$recorder" || fail "pw-record ended early"
  wait "$recorder" || true
}

# A graph that looks right can still carry silence, so what counts is the
# recording, where silence is zero bytes. Half a second of sound is enough.
has_sound() {
  (($(tr -d '\0' <"$1" | wc -c) > 48000))
}

# audiotestsrc goes quiet until its next start when a late cycle leaves it
# without a free buffer. It says so, which tells its silence from Spectral's.
tone_stalls() {
  grep -c 'out of buffers' "$logs/pipewire.log" || true
}

# hear <name>: passes once a recording has sound in it, trying again only
# when it was the tone that stopped.
hear() {
  local take=$HOME/$1.wav stalls
  for _ in 1 2 3 4 5; do
    stalls=$(tone_stalls)
    record "$take"
    await 20 at_rest
    if has_sound "$take"; then
      return
    fi
    if (($(tone_stalls) == stalls)); then
      fail "$mic delivered silence to the $1 recording"
    fi
  done
  fail "$tone kept stalling, so the $1 recording proves nothing"
}

# Off on a new install, so the mic leaves the default alone.
default=$tone
await 30 at_rest
system_default on
default=$mic
await 20 at_rest
# Twice, because waking the pipeline again is not the same as starting it.
hear first
hear second
# WirePlumber makes a mic that was once the default the default again when it
# reappears, so this fails unless turning the setting off hands it back.
system_default off
default=$tone
await 20 at_rest
echo "mic check: $mic is linked at both ends, idles unused, delivered sound twice and is the default source only when asked"
