#!/bin/sh
set -eu
export LC_ALL=C
binary=./target/release/kopru

case "${1-}" in
    bench)
        shift
        test "$#" -gt 0 || exit 2
        for peer do
            "$binary" bench --peer "$peer"
        done
        exit
        ;;
    serve|client) ;;
    *) echo "usage: sh bench/accept.sh bench IP ... | serve|client --peer IP ..." >&2; exit 2 ;;
esac

"$binary" "$@" &
child=$!
trap 'kill -TERM "$child" 2>/dev/null || true' EXIT
trap 'exit 1' HUP INT TERM
sleep 1
kill -0 "$child"
echo "Press Return when both processes are connected. Keep both Macs idle for five minutes."
read -r answer
cpu_time() {
    ps -p "$child" -o time= | awk -F: 'NF >= 2 { print $(NF-1)*60 + $NF; found=1 } END { if (!found) exit 1 }'
}
started=$(date +%s)
before=$(cpu_time)
sleep 300
after=$(cpu_time)
ended=$(date +%s)
awk -v role="$1" -v start="$before" -v finish="$after" -v seconds="$((ended-started))" '
    END {
        if (seconds < 300 || finish < start) exit 1
        printf "%s wall=%ds cpu=%.2fs mean=%.4f%%\n", role, seconds, finish-start, 100*(finish-start)/seconds
    }' </dev/null
echo "Idle window complete. Test crossing, keys, buttons, scroll and escape; stop with Control+C."
wait "$child"
