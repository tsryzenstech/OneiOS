#!/bin/sh
# OneiOS standalone image for the Galaxy S24 Ultra: the service that runs iOS (/system/bin/oneios-treble-init).
# docs/port-handoff/s24u-standalone-rom.md
#
# It does what the One UI switch and its helpers do around a session, because no One UI is there to do it:
# - starts xnuhost in a mount namespace of its own with the stage as its /data, as the switch does;
# - watches the battery and the case: the CPU caps of the switch, iOS stopped at 55 C (and started again only once the
#   battery is down to 42 C), power off at 60 C, and power off when the battery is empty;
# - acts on session/return.request, which xnuhost only writes;
# - starts iOS again after a crash, uses the runtime of the system image when the one on /data does not start, and
#   leaves iOS off after repeated failures. adb always stays up.
# It reads the volume key once, at boot, and never grabs a key. It writes nothing under /sys/power.
set -u

STAGE=/data/local/tmp/oneios
SYS=/sys
PROC=/proc
SELF=/system/bin/oneios-treble-init
EMBEDDED=/system/etc/oneios/runtime
TICK=5
GRACE=20
# iOS starts at 62 % of the CPU's top clock for this many looks (40 s), as after the switch: without it the chip went to
# 95 C before the first frame (docs/port-handoff/ikernel-thermal-efficiency.md). standalone-boot-pace=0 turns it off.
PACE_LOOKS=8
# How often a held service looks at the battery before it ends; 0 is until the phone goes off.
HOLD_LOOKS=0

SESSION=$STAGE/session
CTL=$STAGE/control
LOGS=$STAGE/logs
CONF=$STAGE/config/xnuhost.conf
XLOG=$LOGS/xnuhost.log
FAILURES=$CTL/standalone.failures
BATTERY=$SYS/class/power_supply/battery

# Tenths of a degree C. The caps are the One UI switch's (oneios_switch.sh --cpu-cap): battery 50/52/55 C at 80/60/60 %
# of each cluster's top clock, case 45/47/50 C at 80/65/50 %, one step back after three readings 2 C lower.
STOP_AT=550
RESUME_AT=420
START_BELOW=480
POWEROFF_AT=600

now() { date '+%Y-%m-%d %H:%M:%S' 2>/dev/null || echo boot; }
say() {
	printf '[%s] %s\n' "$(now)" "$*" >>"$LOGS/standalone.log" 2>/dev/null
	printf '<6>oneios-standalone: %s\n' "$*" 2>/dev/null >/dev/kmsg
	return 0
}
# `phone pull-log --native --stopped` finds a session by these lines, in the generic image's words.
record() { printf '[%s] oneios-treble: %s\n' "$(now)" "$*" >>"$LOGS/treble-init.log" 2>/dev/null; }
conf_get() { sed -n "s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*//p" "$CONF" 2>/dev/null | tail -n 1 | tr -d ' \t\r'; }
number() { case "$1" in '' | *[!0-9]*) echo "$2" ;; *) echo "$1" ;; esac; }
read_node() {
	node_value=""
	read -r node_value 2>/dev/null <"$1" || :
	number "$node_value" "$2"
}

# --- inside the session's mount namespace ---------------------------------------------------------------------------

private_data() { # <runtime folder>: the stage over /data in this namespace only
	[ "$(readlink $PROC/self/ns/mnt)" != "$(readlink $PROC/1/ns/mnt)" ] || return 1
	mount -o rprivate none / || return 1
	# A shared /data would put the stage over the phone's own.
	! grep -E '^[^-]* / /data .*shared:' $PROC/self/mountinfo >/dev/null || return 1
	runtime=$1
	case "$runtime" in "$STAGE"/*) runtime=/data/${runtime#"$STAGE"/} ;; esac
	mount -o bind "$STAGE" /data || return 1
	if [ "$runtime" != /data/runtime ]; then
		mkdir -p /data/runtime && mount -o bind "$runtime" /data/runtime || return 1
	fi
	for dir in runtime image config control sapd-kit; do
		[ -d "/data/$dir" ] || continue
		mount -o bind "/data/$dir" "/data/$dir" && /data/runtime/bin/xnuhost --ro-bind "/data/$dir" || return 1
	done
}

if [ "${1:-}" = --inner ]; then
	runtime=$2
	base=/data
	if ! private_data "$runtime"; then
		# The namespace is gone with this shell: ask for the plain start instead.
		echo "oneios inner: no private /data"
		exit 71
	fi
	set -- "$base/runtime/bin/xnuhost" --image "$base/image" --runtime "$base/runtime"
	export ONEIOS_IMAGE=$base/image ONEIOS_RUNTIME=$base/runtime
elif [ "${1:-}" = --plain ]; then
	# Without the namespace: everything but the services that need /data/runtime and /data/image (sapd).
	base=$STAGE
	set -- "$2/bin/xnuhost" --image "$STAGE/image" --runtime "$2" --set "ikernel-root=$STAGE/ikernel-root"
	export ONEIOS_IMAGE=$STAGE/image ONEIOS_RUNTIME=$2
else
	base=""
fi
if [ -n "$base" ]; then
	cd "$base" && mkdir -p "$base/data" "$base/session/tmp" && chmod 0700 "$base/data" "$base/session/tmp" || exit 70
	# init may have put the service in a restricted group: iOS gets every core and no clamp. The cgroup v2 group stays
	# init's: that is how init ends iOS with the service, and this kernel has no memory.swap.max for a group of our own.
	echo $$ 2>/dev/null >/dev/cpuset/cgroup.procs
	echo $$ 2>/dev/null >/dev/cpuctl/cgroup.procs
	# This service is exempt from the OOM killer, iOS is what goes first.
	echo 500 2>/dev/null >$PROC/$$/oom_score_adj
	export ONEIOS_SESSION_ABI=1 ONEIOS_MODE=ikernel ONEIOS_ENGINE=ikernel ONEIOS_AUDIO_HOST_VOLUME=ios
	export ONEIOS_DATA=$base/data ONEIOS_SESSION=$base/session TMPDIR=$base/session/tmp
	echo $$ >"$base/session/xnuhost.pid" || exit 70
	exec "$@" --session-abi 1 --mode ikernel --data "$base/data" --session "$base/session" \
		--set session-mode=takeover --set display=drm
fi

# --- the service ----------------------------------------------------------------------------------------------------

mkdir -p "$SESSION" "$CTL" "$LOGS" "$STAGE/config" "$STAGE/data" "$STAGE/image"

# iOS stays off and adb stays up. The battery is still watched: nothing else would turn the phone off in time.
hold() {
	say "iOS stays off: $*"
	say "adb is up: oneios-tool phone log --file standalone, then oneios-tool phone gsi service start"
	screen_off
	setprop sys.oneios.standalone.held 1
	hot_for=0 empty_for=0 looks=0
	while [ $HOLD_LOOKS = 0 ] || [ $looks -lt $HOLD_LOOKS ]; do
		temp=$(battery_temp)
		if [ "$temp" -ge $POWEROFF_AT ]; then hot_for=$((hot_for + 1)); else hot_for=0; fi
		[ $hot_for -lt 3 ] || power_off thermal,battery "the battery is at $temp tenths of a degree with iOS off"
		if battery_empty; then empty_for=$((empty_for + 1)); else empty_for=0; fi
		[ $empty_for -lt 3 ] || power_off battery "the battery is empty"
		looks=$((looks + 1))
		sleep $TICK
	done
	exit 0
}
screen_off() { echo 0 2>/dev/null >"$SYS/class/backlight/panel0-backlight/brightness"; }

power_off() { # <reason of sys.powerctl> <why>
	say "powering off: $2"
	sync
	setprop sys.powerctl "shutdown,$1"
	exit 0
}

battery_temp() { read_node "$BATTERY/temp" 0; }
battery_empty() {
	[ "$(read_node "$BATTERY/capacity" 100)" = 0 ] || return 1
	state=""
	read -r state 2>/dev/null <"$BATTERY/status" || :
	[ "$state" = Discharging ]
}

level_of() { # <reading> <first> <second> <third threshold>
	if [ "$1" -ge "$4" ]; then echo 3
	elif [ "$1" -ge "$3" ]; then echo 2
	elif [ "$1" -ge "$2" ]; then echo 1
	else echo 0; fi
}
bat_level=0 bat_low=0 case_level=0 case_low=0 cap_written=100 pace=0
cpu_cap() { # <battery> <case>: both in tenths of a degree
	new=$(level_of "$1" 500 520 $STOP_AT)
	if [ "$new" -gt $bat_level ]; then bat_level=$new bat_low=0
	elif [ $bat_level -gt 0 ] && [ "$(level_of $(($1 + 20)) 500 520 $STOP_AT)" -lt $bat_level ]; then
		bat_low=$((bat_low + 1))
		[ $bat_low -lt 3 ] || bat_level=$((bat_level - 1)) bat_low=0
	else bat_low=0; fi
	new=$(level_of "$2" 450 470 500)
	if [ "$new" -gt $case_level ]; then case_level=$new case_low=0
	elif [ $case_level -gt 0 ] && [ "$(level_of $(($2 + 20)) 450 470 500)" -lt $case_level ]; then
		case_low=$((case_low + 1))
		[ $case_low -lt 3 ] || case_level=$((case_level - 1)) case_low=0
	else case_low=0; fi
	case $bat_level in 0) cap=100 ;; 1) cap=80 ;; *) cap=60 ;; esac
	case $case_level in 0) case_cap=100 ;; 1) case_cap=80 ;; 2) case_cap=65 ;; *) case_cap=50 ;; esac
	[ $case_cap -ge $cap ] || cap=$case_cap
	why=""
	if [ $pace -gt 0 ]; then
		pace=$((pace - 1))
		[ $cap -le 62 ] || cap=62 why=", iOS is starting"
	fi
	[ $cap != 100 ] || release_limit
	[ $cap != $cap_written ] || return 0
	for policy in "$SYS"/devices/system/cpu/cpufreq/policy*; do
		top=$(read_node "$policy/cpuinfo_max_freq" 0)
		[ "$top" -gt 0 ] || continue
		echo $((top / 100 * cap)) 2>/dev/null >"$policy/scaling_max_freq"
	done
	say "CPU cap $cap % (battery $1, case $2, tenths of a degree$why)"
	cap_written=$cap
}
# Samsung's camera library can leave a ceiling for every core behind (1.8 GHz). One UI's framework lifts it, here nobody.
release_limit() {
	limit=$SYS/devices/system/cpu/cpufreq_limit/cpufreq_max_limit
	ceiling=$(read_node "$limit" 0)
	[ "$ceiling" -gt 0 ] || return 0
	echo -1 2>/dev/null >"$limit" && say "Samsung's CPU ceiling $ceiling released"
}
# As after the switch: the lowest clock of each cluster is the hardware's, not what Android's boot scripts chose.
lowest_clocks() {
	for policy in "$SYS"/devices/system/cpu/cpufreq/policy*; do
		low=$(read_node "$policy/cpuinfo_min_freq" 0)
		[ "$low" = 0 ] || echo "$low" 2>/dev/null >"$policy/scaling_min_freq"
	done
}

session_pid() { read_node "$SESSION/xnuhost.pid" 0; }
session_alive() {
	pid=$(session_pid)
	[ "$pid" -gt 1 ] && kill -0 "$pid" 2>/dev/null
}
stop_ios() { # <why>: SIGTERM so that iOS can write its data, SIGKILL after the grace
	session_alive || return 0
	say "stopping iOS: $1"
	kill -TERM "$pid" 2>/dev/null
	left=$GRACE
	while [ "$left" -gt 0 ] && kill -0 "$pid" 2>/dev/null; do
		sleep 1
		left=$((left - 1))
	done
	kill -0 "$pid" 2>/dev/null || return 0
	say "xnuhost did not end in $GRACE s: killed"
	kill -KILL "$pid" 2>/dev/null
}
# What a killed xnuhost leaves behind: every process still in the session's namespace.
end_namespace() {
	[ -n "${session_ns:-}" ] && [ "$session_ns" != "$(readlink $PROC/self/ns/mnt)" ] || return 0
	for proc in "$PROC"/[0-9]*; do
		[ "$(readlink "$proc/ns/mnt" 2>/dev/null)" = "$session_ns" ] || continue
		kill -KILL "${proc##*/}" 2>/dev/null
	done
	session_ns=""
}
# xnuhost undoes these when it ends by itself. After a SIGKILL nobody else does: a lit flash LED, which heats a phone
# whose iOS was stopped for the heat, the hotspot's password file, and its firewall rules with forwarding left on
# (hotspot_leftovers in oneios_return.sh).
clean_up() {
	for led in "$SYS"/class/leds/led:switch_*/brightness "$SYS/class/camera/flash/rear_flash"; do
		[ "$(read_node "$led" 0)" = 0 ] || { echo 0 2>/dev/null >"$led" && say "flash LED turned off"; }
	done
	rm -rf "$STAGE/data/ikernel-scratch/hotspot"
	iptables -w 5 -S oneios_hs_in >/dev/null 2>&1 || return 0 # made first and removed last
	ip -4 rule del to 172.20.10.0/28 lookup 210 pref 16013 2>/dev/null
	ip -4 rule del to 172.20.11.0/28 lookup 210 pref 16013 2>/dev/null
	ip -4 route flush table 210 2>/dev/null
	for rule in "filter INPUT in -i swlan0" "filter FORWARD fwd -i swlan0" "filter FORWARD fwd -o swlan0" \
		"mangle FORWARD mss -i swlan0" "mangle FORWARD mss -o swlan0" "nat POSTROUTING nat"; do
		# shellcheck disable=SC2086
		set -- $rule
		table=$1 chain=$2 own=oneios_hs_$3
		shift 3
		iptables -w 5 -t "$table" -D "$chain" "$@" -j "$own" 2>/dev/null
		iptables -w 5 -t "$table" -F "$own" 2>/dev/null
		iptables -w 5 -t "$table" -X "$own" 2>/dev/null
	done
	echo 0 2>/dev/null >"$PROC/sys/net/ipv4/ip_forward"
	say "hotspot rules of a killed session removed"
}

trap 'stop_ios "the service was asked to stop"; exit 0' TERM

manual=0
[ "$(getprop sys.oneios.standalone.started)" = 1 ] && manual=1
setprop sys.oneios.standalone.started 1
setprop sys.oneios.standalone.held 0
say "start (manual $manual, build $(getprop ro.oneios.treble.ios_build), kernel $(uname -r))"
[ -r "$BATTERY/temp" ] || say "$BATTERY/temp cannot be read: only xnuhost watches the battery"

# Samsung's and Qualcomm's rc files wait for these before they finish the setup of the clocks, the charger, Wi-Fi and
# the USB modes; Android's framework sets them, and there is none.
if [ "$(getprop sys.boot_completed)" != 1 ]; then
	setprop dev.bootcomplete 1
	setprop sys.boot_completed 1
fi

if [ $manual = 1 ]; then
	rm -f "$FAILURES"
elif getevent -lp 2>/dev/null | grep -q 'KEY_VOLUMEDOWN\*'; then
	hold "Volume Down was held while the phone started"
fi
[ -x "$STAGE/ikernel-root/sbin/launchd" ] ||
	hold "no iOS in $STAGE/ikernel-root yet (oneios-tool phone gsi stage --runtime DIR --profile 24C69 --firmware DIR)"

runtime_ok() { [ -x "$1/bin/xnuhost" ] && [ -x "$1/bin/ikernel" ]; }
runtime=$STAGE/runtime
if [ "$(conf_get standalone-runtime)" = system ] || ! runtime_ok "$runtime"; then
	runtime=$EMBEDDED
	runtime_ok "$runtime" || hold "no runtime, neither in $STAGE/runtime nor in $EMBEDDED"
fi

# The switch's memory setup (iOS's RAM is never swapped).
sync
echo 3 2>/dev/null >$PROC/sys/vm/drop_caches
echo 0 2>/dev/null >$PROC/sys/vm/swappiness
echo advise 2>/dev/null >"$SYS/kernel/mm/transparent_hugepage/shmem_enabled"
lowest_clocks
clean_up

# The end of a session wakes the loop below through this pipe, a $TICK second timeout does otherwise.
rm -f "$CTL/standalone.end"
mkfifo "$CTL/standalone.end" || hold "no pipe in $CTL (is /data full?)"
exec 3<>"$CTL/standalone.end"

wait_until_cool() { # <below, tenths>
	temp=$(battery_temp)
	[ "$temp" -ge "$1" ] || return 0
	say "battery at $temp tenths of a degree: waiting for less than $1"
	screen_off
	hot_for=0
	while temp=$(battery_temp) && [ "$temp" -ge "$1" ]; do
		if [ "$temp" -ge $POWEROFF_AT ]; then hot_for=$((hot_for + 1)); else hot_for=0; fi
		[ $hot_for -lt 3 ] || power_off thermal,battery "the battery is at $temp tenths of a degree with iOS stopped"
		read -r -t $TICK woken <&3
	done
	say "battery at $temp tenths of a degree: going on"
}

how=--inner restarts=0
while :; do
	wait_until_cool $START_BELOW
	failed=$(read_node "$FAILURES" 0)
	if [ "$failed" -ge 3 ]; then
		# The count is not lowered here: a start that crashes the phone forgets $runtime, and only the count can end that
		# loop. The image's own runtime gets one start.
		if [ "$failed" = 3 ] && [ "$runtime" != $EMBEDDED ] && runtime_ok $EMBEDDED; then
			say "$runtime did not start iOS $failed times: using the system image's own"
			runtime=$EMBEDDED how=--inner
		else
			hold "$failed starts in a row failed (see $XLOG)"
		fi
	fi
	# Counted before the start, taken back once iOS is up: a start that takes the whole phone down counts too.
	echo $((failed + 1)) >"$FAILURES"
	sync
	rm -f "$SESSION/xnuhost.pid" "$SESSION/ready" "$SESSION/return.request"
	[ ! -f "$XLOG" ] || mv -f "$XLOG" "$LOGS/xnuhost.prev.log"
	record "launching xnuhost (engine=ikernel, standalone s24u, $how, runtime $runtime)"
	say "starting iOS ($how, runtime $runtime, start $((failed + 1)))"
	[ "$(conf_get standalone-boot-pace)" = 0 ] || pace=$PACE_LOOKS
	cpu_cap "$(battery_temp)" "$(read_node "$BATTERY/lrp" 0)"
	(
		if [ $how = --inner ]; then unshare -m /system/bin/sh $SELF --inner "$runtime"
		else /system/bin/sh $SELF --plain "$runtime"; fi </dev/null >"$XLOG" 2>&1 3>&-
		echo "$?" >&3
	) &
	rc="" ended="" up=0 empty_for=0 session_ns=""
	while [ -z "$rc" ]; do
		read -r -t $TICK rc <&3
		[ -z "$rc" ] || break
		temp=$(battery_temp)
		cpu_cap "$temp" "$(read_node "$BATTERY/lrp" 0)"
		if [ -z "$session_ns" ] && session_alive; then session_ns=$(readlink "$PROC/$pid/ns/mnt" 2>/dev/null); fi
		if [ -f "$SESSION/ready" ]; then
			up=$((up + 1))
			[ $up != 12 ] || rm -f "$FAILURES"
		fi
		if battery_empty; then empty_for=$((empty_for + 1)); else empty_for=0; fi
		if [ "$temp" -ge $STOP_AT ]; then ended=hot
		elif [ $empty_for -ge 3 ]; then ended=empty
		elif [ -e "$SESSION/return.request" ]; then
			ended=asked
			# xnuhost reads the battery every second and may have asked on a reading this loop missed.
			! grep -q "BATTERY SAFEGUARD: battery" "$XLOG" 2>/dev/null || ended=hot
		fi
		if [ -n "$ended" ]; then
			stop_ios "$ended (battery $temp tenths of a degree)"
			read -r -t $GRACE rc <&3
			rc=${rc:-137}
		fi
	done
	was_ready=0
	[ ! -f "$SESSION/ready" ] || was_ready=1
	end_namespace
	clean_up
	say "xnuhost ended with $rc (ready $was_ready, reason ${ended:-its own})"
	record "xnuhost exited (engine=ikernel, rc=$rc)"

	case "$ended" in
	empty) power_off battery "the battery is empty" ;;
	hot)
		rm -f "$FAILURES"
		wait_until_cool $RESUME_AT
		continue
		;;
	asked)
		rm -f "$FAILURES"
		[ "$(conf_get standalone-end)" != stay ] || hold "iOS asked to end (standalone-end=stay)"
		power_off userrequested "iOS asked to end and there is no other system to go back to"
		;;
	esac
	if [ "$rc" = 71 ] && [ $how = --inner ]; then
		say "no mount namespace of its own: starting without one (the App Store services stay off)"
		how=--plain
		echo "$failed" >"$FAILURES"
		continue
	fi
	if [ $was_ready = 1 ]; then
		if [ "$rc" = 0 ]; then
			rm -f "$FAILURES"
			[ "$(conf_get standalone-end)" != stay ] || hold "iOS was shut down (standalone-end=stay)"
			power_off userrequested "iOS was shut down"
		fi
		# A restart iOS asked for (3) or a crash after a good start.
		[ "$rc" != 3 ] && [ $up -lt 12 ] || rm -f "$FAILURES"
		restarts=$((restarts + 1))
		[ $restarts -le 16 ] || hold "16 restarts in one boot"
	fi
done
