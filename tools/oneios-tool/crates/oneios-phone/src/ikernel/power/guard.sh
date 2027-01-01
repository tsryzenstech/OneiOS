# `oneios-tool phone ikernel power`, the part on the phone (power.rs fills in its settings and starts it as root).
#   start    checks, then the watchdog, then the measurement, each in a session of its own
#   watchdog puts batt_slate_mode back when the measurement ends, the host's heartbeat stops, a limit is passed,
#            the fixed time is over, or on SIGTERM/SIGINT; it runs before charging is suspended
#   measure  suspends charging where --suspend-charging asked for it, samples, and puts the value back itself too,
#            also when the watchdog is gone. Without that option nothing here writes to batt_slate_mode
#   beat     the host's one connection: numbers in, the state out
#   restore  by hand; report: what the last run left
# The only file outside its own folder this script opens for writing is batt_slate_mode. No clock limit, no suspend.
D=@DIR@
B=@BATTERY@
NODE=$B/batt_slate_mode
RUN=@SECONDS@ SETTLE=@SETTLE@ MAX=@MAX@ GRACE=@GRACE@ DETACHED=@DETACHED@ SUSPEND=@SUSPEND@
MIN_LEVEL=@MIN_LEVEL@ MAX_TEMP=@MAX_TEMP@
export LC_ALL=C
umask 077

# number FILE: V is the whole number in it, else V is empty and the call fails. Shell built-ins only, as in every
# function the sampling loop uses: no process per sample.
number() {
    V=
    [ -r "$1" ] && { IFS= read -r V < "$1"; } 2>/dev/null
    case "${V#-}" in ''|*[!0-9]*) V=; return 1 ;; esac
}

# T: seconds of a clock that also runs while the phone sleeps. STAMP: the same with its hundredths.
now() {
    STAMP= rest=
    [ -r /proc/uptime ] && read -r STAMP rest < /proc/uptime
    [ -n "$STAMP" ] || STAMP=$(date +%s)
    T=${STAMP%%.*}
}

# identity PID: I is its start time. Fails when it has ended.
identity() {
    I=0 line=
    kill -0 "$1" 2>/dev/null || return 1
    [ -r /proc/self/stat ] || return 0 # a host without /proc
    { IFS= read -r line < "/proc/$1/stat"; } 2>/dev/null
    line=${line##*") "}
    case "$line" in ''|Z*|X*) return 1 ;; esac
    set -f
    set -- $line
    set +f
    I=${20}
}

# In one step: the other process never sees half a line.
mark() { identity $$ && echo "$$ $I" > "$D/$1.new" && mv -f "$D/$1.new" "$D/$1.pid"; }

# alive NAME: P is that process, still the one that wrote the file (a pid is used again).
alive() {
    P= S=
    [ -r "$D/$1.pid" ] && { read -r P S < "$D/$1.pid"; } 2>/dev/null
    case "$P$S" in ''|*[!0-9]*) return 1 ;; esac
    [ -n "$S" ] && [ "$P" -gt 1 ] && identity "$P" && [ "$I" = "$S" ]
}

previous() {
    number "$D/previous" || V=0
    PREV=$V
}

# Writes the previous value until the phone reads it back. Nothing is written where it is there already.
restore() {
    [ -e "$NODE" ] || return 0
    number "$NODE" && [ "$V" = "$PREV" ] && return 0
    n=0
    while [ $n -lt 10 ]; do
        { echo "$PREV" > "$NODE"; } 2>/dev/null
        number "$NODE" && [ "$V" = "$PREV" ] && return 0
        n=$((n + 1))
        sleep 0.5
    done
    return 1
}

outcome() {
    number "$NODE"
    echo "restored=$1 value=${V:-unreadable} why=$2" > "$D/outcome"
}

condition() { # NAME: the battery's level, temperature and status, for the report
    number "$B/capacity"; level=$V
    number "$B/temp"; temp=$V
    status=
    [ -r "$B/status" ] && read -r status < "$B/status"
    echo "${level:--} ${temp:--} ${status:--}" > "$D/$1"
}

# The watchdog's end. The measurement goes first, so that nothing can suspend charging again after the restore.
finish() {
    trap '' HUP INT TERM
    rm -f "$D/armed"
    if alive measure; then
        kill -TERM "$P" 2>/dev/null
        k=0
        while [ $k -lt 10 ] && alive measure; do k=$((k + 1)); sleep 0.3; done
        alive measure && kill -KILL "$P" 2>/dev/null
    fi
    k=0
    until restore; do
        outcome FAILED "$1"
        echo ended > "$D/state"
        k=$((k + 1))
        [ $k -lt 60 ] || exit 1
        sleep 5
    done
    outcome ok "$1"
    condition after
    echo ended > "$D/state"
    exit 0
}

watchdog() {
    trap '' HUP
    previous
    trap 'finish "the watchdog got a signal"' INT TERM
    mark watchdog || exit 1
    now
    begun=$T seen=$T last=
    echo armed > "$D/armed"
    while :; do
        now
        case "$T" in ''|*[!0-9]*) finish "no clock" ;; esac
        [ $((T - begun)) -lt "$MAX" ] || finish "the fixed maximum of $MAX s"
        if [ -e "$D/finished" ]; then
            why=
            read -r why < "$D/finished"
            finish "${why:-the measurement ended}"
        fi
        if [ -e "$D/measure.pid" ]; then
            alive measure || [ -e "$D/finished" ] || finish "the measurement was killed"
        else
            [ $((T - begun)) -lt 10 ] || finish "the measurement never started"
        fi
        if [ "$DETACHED" = 0 ]; then
            beat=
            { read -r beat < "$D/beat"; } 2>/dev/null
            if [ -n "$beat" ] && [ "$beat" != "$last" ]; then last=$beat seen=$T; fi
            [ $((T - seen)) -lt "$GRACE" ] || finish "no heartbeat from the host for $GRACE s"
        fi
        if [ "$SUSPEND" = 0 ]; then sleep 0.5; continue; fi
        number "$B/capacity" && [ "$V" -ge "$MIN_LEVEL" ] || finish "the battery is below $MIN_LEVEL% or unreadable"
        number "$B/temp" && [ "$V" -le "$MAX_TEMP" ] || finish "the battery is above $((MAX_TEMP / 10)) C or unreadable"
        sleep 0.5
    done
}

leave() { # WHY STATUS
    trap '' HUP INT TERM
    restore
    echo "$1" > "$D/finished"
    exit "$2"
}

measure() {
    trap '' HUP
    previous
    trap 'leave "the measurement got a signal" 1' INT TERM
    mark measure || exit 1
    sleep 1 # `start` has answered before the link can drop
    [ -e "$D/armed" ] && alive watchdog || leave "no watchdog" 1
    if [ "$SUSPEND" = 1 ]; then
        { echo 1 > "$NODE"; } 2>/dev/null
        number "$NODE" && [ "$V" = 1 ] || leave "the phone did not take batt_slate_mode 1" 1
    fi
    echo settling > "$D/state"
    now
    end=$((T + SETTLE))
    while [ "$T" -lt "$end" ]; do
        alive watchdog || leave "the watchdog was killed" 1
        sleep 0.2
        now
    done
    exec 3> "$D/samples"
    echo measuring > "$D/state"
    end=$((T + RUN)) k=0
    while [ "$T" -lt "$end" ]; do
        number "$B/current_now" && current=$V && number "$B/voltage_now" && echo "$STAMP $current $V" >&3
        k=$((k + 1))
        if [ $((k % 5)) = 0 ]; then
            alive watchdog || leave "the watchdog was killed" 1
            [ -e "$D/stop" ] && break
        fi
        sleep 0.2
        now
    done
    leave "the measurement is complete" 0
}

refuse() {
    echo "@@REFUSED $1"
    exit 3
}

# init kills adbd's whole cgroup when adbd restarts, sessions of their own included: that must not reach the watchdog.
outlives_adb() {
    [ -r /proc/self/cgroup ] || return 0
    while IFS= read -r line; do
        case "$line" in
            0::*/pid_*)
                p=${line##*/pid_} name=
                p=${p%%/*}
                { read -r name < "/proc/$p/comm"; } 2>/dev/null
                [ "$name" != adbd ] || return 1
                ;;
        esac
    done < /proc/self/cgroup
    return 0
}

start() {
    alive watchdog && refuse "a measurement is running (phone ikernel power --restore ends it)"
    if [ -e "$NODE" ]; then
        number "$NODE" || refuse "batt_slate_mode cannot be read"
        [ "$V" = 0 ] || refuse "batt_slate_mode is already $V: charging is suspended. Run phone ikernel power --restore first"
    fi
    if [ "$SUSPEND" = 1 ]; then
        [ -e "$NODE" ] || refuse "this phone has no batt_slate_mode: charging cannot be suspended"
        number "$B/capacity" || refuse "the battery level cannot be read"
        [ "$V" -ge "$MIN_LEVEL" ] || refuse "the battery is at $V%, below $MIN_LEVEL%"
        number "$B/temp" || refuse "the battery temperature cannot be read"
        [ "$V" -le "$MAX_TEMP" ] || refuse "the battery is at $((V / 10)) C, above $((MAX_TEMP / 10)) C"
    fi
    outlives_adb || refuse "root's shell is in adbd's cgroup: the watchdog would end with adb"
    setsid=setsid
    command -v setsid >/dev/null 2>&1 || setsid="@BUSYBOX@ setsid"
    rm -f "$D/armed" "$D/finished" "$D/stop" "$D/samples" "$D/outcome" "$D/after" "$D/watchdog.pid" "$D/measure.pid"
    echo 0 > "$D/previous"
    echo "$SUSPEND" > "$D/suspend"
    echo start > "$D/beat"
    echo starting > "$D/state"
    condition before
    # Job control: a plain background job starts with SIGINT ignored, and a shell cannot trap it then.
    set -m 2>/dev/null
    $setsid @SH@ "$D/power.sh" watchdog </dev/null >/dev/null 2>"$D/watchdog.err" &
    n=0
    until [ -e "$D/armed" ]; do
        n=$((n + 1))
        [ $n -le 50 ] || refuse "the watchdog did not start; charging was not touched"
        sleep 0.1
    done
    $setsid @SH@ "$D/power.sh" measure </dev/null >/dev/null 2>"$D/measure.err" &
    echo "@@STARTED"
}

by_hand() {
    if alive watchdog; then
        kill -TERM "$P"
        n=0
        while [ $n -lt 20 ] && alive watchdog; do n=$((n + 1)); sleep 0.5; done
    fi
    [ -e "$NODE" ] || refuse "this phone has no batt_slate_mode"
    previous
    if restore; then outcome ok "by hand"; else outcome FAILED "by hand"; fi
    read -r line < "$D/outcome"
    echo "@@OUTCOME $line"
    condition now
    read -r line < "$D/now"
    echo "@@NOW $line"
}

report() {
    for name in state outcome before after suspend; do
        line=
        [ -r "$D/$name" ] && read -r line < "$D/$name"
        echo "@@$name $line"
    done
    number "$NODE"
    [ -e "$NODE" ] || V=none
    echo "@@node ${V:-unreadable}"
    condition now
    read -r line < "$D/now"
    echo "@@now $line"
    echo "@@sleep $(command -v sleep)"
    echo "@@thermal $(tail -c 131072 "@LOG@" 2>/dev/null | grep 'thermal: .* battery ' | tail -n 1)"
    echo "@@samples"
    [ -r "$D/samples" ] && cat "$D/samples"
    echo "@@end"
}

case "$1" in
    start) start ;;
    watchdog) watchdog ;;
    measure) measure ;;
    restore) by_hand ;;
    report) report ;;
    beat)
        while read -r line; do
            if [ "$line" = stop ]; then echo stop > "$D/stop"; else echo "$line" > "$D/beat"; fi
            line=
            { read -r line < "$D/state"; } 2>/dev/null
            echo "$line"
        done
        ;;
    *) exit 2 ;;
esac
