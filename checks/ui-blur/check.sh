#!/usr/bin/env bash
# From the workspace root, after building rustudio. The config stays isolated.
set -eu
out=$(mktemp -d)
echo "UIBlur captures in $out"
bin=${RUSTUDIO_BIN:-target/release/rustudio}
place=checks/ui-blur/strengths.rbxlx
args=("$place" --no-plugins --no-addons --window 1050x650)
mkdir -p "$out"/{off,on}/rustudio
printf '%s\n' '{"features":{"ui_blur":true}}' > "$out/on/rustudio/beta_features.json"
export RUSTUDIO_PERF_QUALITY=manual RUSTUDIO_PERF_DETAIL=high
XDG_CONFIG_HOME="$out/off" "$bin" "${args[@]}" --action beta_features@0.4 \
    --shot-after 1.4 --screenshot "$out/modal.png"
for state in off on; do
    export XDG_CONFIG_HOME="$out/$state"
    # The fixture is local and unlinked. Neither action should reach the picker.
    action=publish
    if [ "$state" = on ]; then action=publish_as; fi
    "$bin" "${args[@]}" --action "$action@0.4" --shot-after 1.4 \
        --screenshot "$out/$state-blocked.png" --log "$out/$state-blocked.txt"
    grep -q 'Studio-only beta instances' "$out/$state-blocked.txt"
    "$bin" "${args[@]}" --no-ui --shot-after 1.5 --screenshot "$out/$state.png"
    "$bin" "${args[@]}" --no-ui --play --from-play --no-core-ui --shots 2,5 \
        --screenshot "$out/$state-play.png" --log "$out/$state.txt"
    grep -q 'UIBlur defaults OK' "$out/$state.txt"
done
for tier in medium low; do
    RUSTUDIO_PERF_DETAIL=$tier "$bin" "${args[@]}" --no-ui --headless \
        --shot-after 1.5 --screenshot "$out/$tier.png"
done

# The text strip is in a separate ScreenGui. All three panels should
# attenuate its contrast. Their labels are above the masks and stay sharp.
if command -v magick >/dev/null; then
    contrast() {
        magick "$out/$1.png" -crop "210x60+$2+318" -colorspace Gray -format '%[fx:standard_deviation]' info:
    }
    for pair in 'off on' 'off-play-5s on-play-5s' 'off medium' 'off low'; do
        read -r before after <<< "$pair"
        for x in 90 410 740; do
            awk -v a="$(contrast "$before" "$x")" -v b="$(contrast "$after" "$x")" \
                'BEGIN {exit !(a > 0.08 && b < 0.95*a)}' || {
                echo "Expected lower contrast in $after at x=$x" >&2
                exit 1
            }
        done
    done
fi
