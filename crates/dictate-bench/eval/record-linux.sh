#!/usr/bin/env bash
# Record eval cases live through a real audio stack on Linux, without a
# sound card: a private PulseAudio daemon with a null sink ("meeting") plays
# each file in real time, and the app's capture loop records the sink's
# monitor through cpal -> ALSA -> the PulseAudio ALSA plugin, exactly the
# path a monitor source ("system audio") takes on a desktop.
#
#   crates/dictate-bench/eval/record-linux.sh --worker DIR --models DIR --sets DIR [eval args...]
#
# Needs: pulseaudio, pulseaudio-utils and libasound2-plugins
# (apt-get install pulseaudio pulseaudio-utils libasound2-plugins).
set -euo pipefail

root=$(cd "$(dirname "$0")/../../.." && pwd)
pa=$(mktemp -d)
# PulseAudio keeps its state under HOME; keep cargo's own homes where they were.
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$pa" XDG_RUNTIME_DIR="$pa/run"
mkdir -m 700 "$XDG_RUNTIME_DIR"
cleanup() { pulseaudio --kill 2>/dev/null || true; rm -rf "$pa"; }
trap cleanup EXIT

pulseaudio --daemonize=yes --exit-idle-time=-1 -n \
  --load=module-native-protocol-unix \
  --load="module-null-sink sink_name=meeting sink_properties=device.description=Meeting"
for _ in $(seq 50); do pactl info >/dev/null 2>&1 && break; sleep 0.1; done
pactl set-default-source meeting.monitor

cargo build --release --locked -p dictate-service --example eval --features capture \
  --manifest-path "$root/Cargo.toml"
# The PulseAudio ALSA plugin's device, as cpal names it.
device="Playback/recording through the PulseAudio sound server"
"$root/target/release/examples/eval" --record "$device" --play "paplay -d meeting {}" "$@"
