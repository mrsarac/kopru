#!/bin/sh
# Run once per Mac, mini first. Supply explicit peer addresses with local scopes.
set -eu
umask 077
if [ "$#" != 5 ]; then
    echo "usage: sh bench/wifi.sh mini|m3 NEW_DIR PEER_V4 PEER_V6%enN PEER_AWDL%awdl0" >&2
    exit 2
fi
side=$1 dir=$2 infra=$3 ipv6=$4 direct=$5
case "$side" in m3|mini) ;; *) exit 2 ;; esac
mkdir "$dir"
if [ "$side" = m3 ]; then
    python3 bench/radio.py >"$dir/radio.csv" &
    observer=$!
    trap 'kill -TERM "$observer"; wait "$observer"' EXIT
fi

measure_pair() {
    label=$1 path=$2
    shift 2
    case "$path" in
        infra) set -- --peer "$infra" "$@" ;;
        ipv6) set -- --peer "$ipv6" "$@" ;;
        direct) set -- --peer "$direct" "$@" ;;
        both) set -- --peer "$infra" --multipath --peer "$direct" "$@" ;;
    esac
    if [ "$side" = mini ]; then set -- --listen "$@"; fi
    echo "$(date +%T) $label"
    # Set the control explicitly so results stay comparable as defaults evolve.
    ./target/release/kopru bench --wifi --samples 10000 --interval-ms 4 \
        --service none --qos interactive --copies 1 --spacing-ms 0 --dscp 0 --warm-hz 0 \
        --timeline "$dir/$label.$side.csv" "$@" >"$dir/$label.$side.log" 2>&1
    cat "$dir/$label.$side.log"
}

measure_pair 01-base infra
measure_pair 02-vo infra --service vo
measure_pair 03-rv infra --service rv
measure_pair 04-46 infra --dscp 46
measure_pair 05-48 infra --dscp 48
measure_pair 06-default-qos infra --qos default
measure_pair 07-warm infra --warm-hz 125
measure_pair 08-control infra
measure_pair 09-k2-0 infra --copies 2
measure_pair 10-k2-1 infra --copies 2 --spacing-ms 1
measure_pair 11-k2-2 infra --copies 2 --spacing-ms 2
measure_pair 12-k3-0 infra --copies 3
measure_pair 13-k3-1 infra --copies 3 --spacing-ms 1
measure_pair 14-k3-2 infra --copies 3 --spacing-ms 2
measure_pair 15-awdl direct
measure_pair 16-both both
measure_pair 17-base infra
measure_pair 18-v6 ipv6
measure_pair 19-v6-46 ipv6 --dscp 46
measure_pair 20-v6-48 ipv6 --dscp 48
measure_pair 21-both-vo both --service vo
measure_pair 22-both-rv both --service rv
measure_pair 23-vo-k2-2 infra --service vo --copies 2 --spacing-ms 2
measure_pair 24-both-vo-k2-2 both --service vo --copies 2 --spacing-ms 2
measure_pair 25-both-vo-repeat both --service vo
