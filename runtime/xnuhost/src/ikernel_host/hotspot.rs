// SPDX-License-Identifier: MIT
//! iOS's Personal Hotspot on the phone's own Wi-Fi chip.
//!
//! iOS's `wifid` starts the hotspot with one Apple80211 request (HOST_AP_MODE) that iKernel forwards on
//! `<scratch>/wifi.sock` (`net_uplink.rs`, operations 21 to 24). Everything behind that switch is Linux's:
//!
//! 1. an access-point interface beside the station on the same chip (nl80211, removed by the kernel when xnuhost
//!    dies, because it belongs to our netlink socket);
//! 2. the vendor's own `hostapd` for the beacons and the WPA2 handshake, with a private configuration that is deleted
//!    as soon as it has been read;
//! 3. 172.20.10.1/28 as on an iPhone, a DHCP server and a DNS relay to the session's current resolvers;
//! 4. NAT to whatever table 208 routes to, in chains of our own that are removed again.
//!
//! iOS learns the result from Apple80211 events: 30 when the network is up, 8 when it is down, 12 and 13 for a client
//! that joins or leaves. Nothing runs and nothing is changed on the host until iOS turns the hotspot on.

use std::collections::HashMap;
use std::ffi::CString;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::bt_link::RadioCoex;
use super::net_uplink::{run_ip, Genl, NLM_F_ACK};
use super::supervisor::worker_command;
use onebridges::wifi::nl;
use xh_core::{loge, logi};

const HOSTAPD: &str = "/vendor/bin/hw/hostapd";
/// The name One UI gives its own hotspot's interface.
const AP_IFACE: &str = "swlan0";
const IP_FORWARD: &str = "/proc/sys/net/ipv4/ip_forward";
/// Beside the uplink's table 208 (16015) and AWDL's table 209 (16014), and in front of both.
const TABLE: &str = "210";
const RULE_PRIORITY: &str = "16013";
const NET_PREFIX: u8 = 28;
/// .2 to .14 of the /28.
const LEASES: usize = 13;
/// The iPhone's own limit, and what the carrier bundles give as MISPdpMaxHosts.
const MAX_CLIENTS: u8 = 5;
const LEASE_SECONDS: u32 = 24 * 3600;
const UP_TIMEOUT: Duration = Duration::from_secs(8);
const AWDL_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) const EVENT_MODE_CHANGED: u32 = 8;
pub(super) const EVENT_STA_ARRIVE: u32 = 12;
pub(super) const EVENT_STA_LEAVE: u32 = 13;
pub(super) const EVENT_GROUP_STARTED: u32 = 30;

const NL80211_CMD_NEW_INTERFACE: u8 = 7;
const NL80211_CMD_DEL_INTERFACE: u8 = 8;
const NL80211_ATTR_IFINDEX: u16 = 3;
const NL80211_ATTR_IFNAME: u16 = 4;
const NL80211_ATTR_IFTYPE: u16 = 5;
const NL80211_ATTR_SOCKET_OWNER: u16 = 204;
const NL80211_IFTYPE_AP: u32 = 3;

pub(super) const OFF: u8 = 0;
pub(super) const STARTING: u8 = 1;
pub(super) const ON: u8 = 2;

/// Operation 22's payload: u8 version, u8 hidden, u8 key kind, u8 key length, u8 SSID length, u8 0, u16 channel,
/// u32 channel flags, [32] SSID, [64] key.
pub(super) const START_LEN: usize = 108;
const START_VERSION: u8 = 1;
const C_FLAG_5GHZ: u32 = 0x10;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Key {
    Open,
    Passphrase(Vec<u8>),
    Pmk([u8; 32]),
}

/// The network iOS asked for. No `Debug`: it holds the key.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Request {
    pub ssid: Vec<u8>,
    pub key: Key,
    pub hidden: bool,
    pub channel: u16,
    pub five_ghz: bool,
}

impl Request {
    pub(super) fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != START_LEN || b[0] != START_VERSION {
            return None;
        }
        let (key_len, ssid_len) = (usize::from(b[3]), usize::from(b[4]));
        let ssid = b[12..44].get(..ssid_len).filter(|s| !s.is_empty())?.to_vec();
        let key = b[44..108].get(..key_len)?;
        let key = match b[2] {
            0 if key.is_empty() => Key::Open,
            // hostapd reads the passphrase as a line of text.
            1 if (8..=63).contains(&key_len) && key.iter().all(|c| (0x20..0x7f).contains(c)) => {
                Key::Passphrase(key.to_vec())
            }
            2 => Key::Pmk(key.try_into().ok()?),
            _ => return None,
        };
        let channel = u16::from_le_bytes([b[6], b[7]]);
        let flags = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
        Some(Request { ssid, key, hidden: b[1] != 0, channel, five_ghz: flags & C_FLAG_5GHZ != 0 || channel > 14 })
    }
}

/// What the station is doing when the hotspot starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Station {
    /// Its channel in MHz, 0 when it is not joined.
    pub freq_mhz: u32,
    pub ip: Option<Ipv4Addr>,
}

fn channel_of(freq_mhz: u32) -> Option<u16> {
    match freq_mhz {
        2412..=2472 => Some(((freq_mhz - 2407) / 5) as u16),
        5180..=5825 => Some(((freq_mhz - 5000) / 5) as u16),
        _ => None,
    }
}

fn freq_of(channel: u16) -> u16 {
    if channel <= 14 {
        2407 + channel * 5
    } else {
        5000 + channel * 5
    }
}

/// A channel an access point may start on at once: no radar channel (they need a minute of listening first), and in
/// the 2.4 GHz band only 1 to 11, which every country allows.
fn startable(channel: u16) -> bool {
    matches!(channel, 1..=11 | 36 | 40 | 44 | 48 | 149 | 153 | 157 | 161 | 165)
}

/// The channels to try, best first. In the band iOS asked for, the station's own channel comes first: one radio
/// cannot serve two channels of a band without halving both. Channel 6 is the last resort.
fn channels(req: &Request, station_freq: u32) -> Vec<u16> {
    let station = channel_of(station_freq).filter(|&c| startable(c));
    let asked = Some(req.channel).filter(|&c| startable(c)).or(Some(if req.five_ghz { 44 } else { 6 }));
    let same_band = station.filter(|&c| (c > 14) == req.five_ghz);
    let mut out = Vec::new();
    for c in [same_band, asked, Some(6)].into_iter().flatten() {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hostapd_conf(req: &Request, channel: u16, ctrl_dir: &str) -> String {
    let mut c = format!(
        "interface={AP_IFACE}\ndriver=nl80211\nctrl_interface={ctrl_dir}\nssid2={}\nchannel={channel}\nhw_mode={}\n\
         ieee80211n=1\nwmm_enabled=1\nauth_algs=1\nmax_num_sta={MAX_CLIENTS}\nignore_broadcast_ssid={}\n",
        hex(&req.ssid),
        if channel > 14 { "a" } else { "g" },
        u8::from(req.hidden),
    );
    if channel > 14 {
        c.push_str("ieee80211ac=1\n");
        // 80 MHz where the channel belongs to a block of four, 20 MHz on 165.
        let centre = match channel {
            36..=48 => Some(42),
            149..=161 => Some(155),
            _ => None,
        };
        if let Some(centre) = centre {
            let lower = matches!(channel, 36 | 44 | 149 | 157);
            c.push_str(if lower { "ht_capab=[HT40+][SHORT-GI-40]\n" } else { "ht_capab=[HT40-][SHORT-GI-40]\n" });
            c.push_str(&format!("vht_oper_chwidth=1\nvht_oper_centr_freq_seg0_idx={centre}\n"));
        }
    }
    match &req.key {
        Key::Open => {}
        Key::Passphrase(p) => {
            c.push_str("wpa=2\nwpa_key_mgmt=WPA-PSK\nrsn_pairwise=CCMP\nwpa_passphrase=");
            c.push_str(&String::from_utf8_lossy(p));
            c.push('\n');
        }
        Key::Pmk(k) => {
            c.push_str("wpa=2\nwpa_key_mgmt=WPA-PSK\nrsn_pairwise=CCMP\nwpa_psk=");
            c.push_str(&hex(k));
            c.push('\n');
        }
    }
    c
}

/// 172.20.10.0/28 as on an iPhone, or the next /24's when the phone itself is a client of such a hotspot.
fn network(station: Option<Ipv4Addr>) -> Ipv4Addr {
    let taken = station.is_some_and(|ip| ip.octets()[..3] == [172, 20, 10]);
    Ipv4Addr::new(172, 20, if taken { 11 } else { 10 }, 0)
}

fn host_of(net: Ipv4Addr, n: u8) -> Ipv4Addr {
    let [a, b, c, d] = net.octets();
    Ipv4Addr::new(a, b, c, d + n)
}

type Plan = Vec<Vec<String>>;

fn plan(lines: &str) -> Plan {
    lines
        .lines()
        .map(|l| l.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Address, routing and firewall for the access point. The first word is the program. A client reaches the phone only
/// for DHCP, DNS and ping, and the outside only through the NAT; nothing outside can open a connection to a client.
fn up_plan(net: Ipv4Addr) -> Plan {
    let (i, gw, sub) = (AP_IFACE, host_of(net, 1), format!("{net}/{NET_PREFIX}"));
    plan(&format!(
        "ip -4 addr replace {gw}/{NET_PREFIX} brd {brd} dev {i}
         ip -4 route replace {sub} dev {i} src {gw} table {TABLE}
         ip -4 rule add to {sub} lookup {TABLE} pref {RULE_PRIORITY}
         iptables -w 5 -N oneios_hs_in
         iptables -w 5 -A oneios_hs_in -p udp -m udp --dport 67 -j ACCEPT
         iptables -w 5 -A oneios_hs_in -p udp -m udp --dport 53 -j ACCEPT
         iptables -w 5 -A oneios_hs_in -p tcp -m tcp --dport 53 -j ACCEPT
         iptables -w 5 -A oneios_hs_in -p icmp -j ACCEPT
         iptables -w 5 -A oneios_hs_in -j DROP
         iptables -w 5 -I INPUT 1 -i {i} -j oneios_hs_in
         iptables -w 5 -N oneios_hs_fwd
         iptables -w 5 -A oneios_hs_fwd -i {i} -s {sub} -j ACCEPT
         iptables -w 5 -A oneios_hs_fwd -o {i} -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
         iptables -w 5 -A oneios_hs_fwd -j DROP
         iptables -w 5 -I FORWARD 1 -i {i} -j oneios_hs_fwd
         iptables -w 5 -I FORWARD 1 -o {i} -j oneios_hs_fwd
         iptables -w 5 -t mangle -N oneios_hs_mss
         iptables -w 5 -t mangle -A oneios_hs_mss -p tcp -m tcp --tcp-flags SYN,RST SYN -j TCPMSS --clamp-mss-to-pmtu
         iptables -w 5 -t mangle -I FORWARD 1 -i {i} -j oneios_hs_mss
         iptables -w 5 -t mangle -I FORWARD 1 -o {i} -j oneios_hs_mss
         iptables -w 5 -t nat -N oneios_hs_nat
         iptables -w 5 -t nat -A oneios_hs_nat -s {sub} ! -o {i} -j MASQUERADE
         iptables -w 5 -t nat -I POSTROUTING 1 -j oneios_hs_nat",
        brd = host_of(net, 15),
    ))
}

/// Undoes [`up_plan`] for either network, whatever part of it was carried out (each command may fail).
fn down_plan() -> Plan {
    let i = AP_IFACE;
    plan(&format!(
        "iptables -w 5 -t nat -D POSTROUTING -j oneios_hs_nat
         iptables -w 5 -t nat -F oneios_hs_nat
         iptables -w 5 -t nat -X oneios_hs_nat
         iptables -w 5 -t mangle -D FORWARD -i {i} -j oneios_hs_mss
         iptables -w 5 -t mangle -D FORWARD -o {i} -j oneios_hs_mss
         iptables -w 5 -t mangle -F oneios_hs_mss
         iptables -w 5 -t mangle -X oneios_hs_mss
         iptables -w 5 -D FORWARD -i {i} -j oneios_hs_fwd
         iptables -w 5 -D FORWARD -o {i} -j oneios_hs_fwd
         iptables -w 5 -F oneios_hs_fwd
         iptables -w 5 -X oneios_hs_fwd
         iptables -w 5 -D INPUT -i {i} -j oneios_hs_in
         iptables -w 5 -F oneios_hs_in
         iptables -w 5 -X oneios_hs_in
         ip -4 rule del to 172.20.10.0/{NET_PREFIX} lookup {TABLE} pref {RULE_PRIORITY}
         ip -4 rule del to 172.20.11.0/{NET_PREFIX} lookup {TABLE} pref {RULE_PRIORITY}
         ip -4 route flush table {TABLE}"
    ))
}

fn run_line(line: &[String]) -> bool {
    let Some((program, args)) = line.split_first() else { return true };
    if program == "ip" {
        return run_ip(args);
    }
    worker_command(program)
        .env("PATH", "/system/bin:/vendor/bin:/sbin:/usr/sbin:/bin:/usr/bin")
        .args(args)
        .output()
        .is_ok_and(|o| o.status.success())
}

// ---------------------------------------------------------------- DHCP

const DHCP_MAGIC: [u8; 4] = [0x63, 0x82, 0x53, 0x63];
const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const DECLINE: u8 = 4;
const ACK: u8 = 5;
const NAK: u8 = 6;
const RELEASE: u8 = 7;
const INFORM: u8 = 8;

#[derive(Clone, Copy)]
struct Lease {
    mac: [u8; 6],
    until: Instant,
}

/// Addresses by client, kept while the session runs so a client that comes back keeps its address.
struct Dhcp {
    net: Ipv4Addr,
    leases: [Option<Lease>; LEASES],
}

impl Dhcp {
    fn new(net: Ipv4Addr) -> Self {
        Dhcp { net, leases: [None; LEASES] }
    }

    fn slot_of(&self, ip: Ipv4Addr) -> Option<usize> {
        let slot = u32::from(ip).checked_sub(u32::from(self.net))?.checked_sub(2)? as usize;
        (slot < LEASES).then_some(slot)
    }

    /// The client's own address, else the one it asks for when free, else a never used one, else the one that
    /// expired first.
    fn choose(&self, mac: [u8; 6], wanted: Option<Ipv4Addr>, now: Instant) -> Option<usize> {
        let free = |s: usize| self.leases[s].is_none_or(|l| l.until <= now);
        (0..LEASES)
            .find(|&s| self.leases[s].is_some_and(|l| l.mac == mac))
            .or_else(|| wanted.and_then(|ip| self.slot_of(ip)).filter(|&s| free(s)))
            .or_else(|| (0..LEASES).find(|&s| self.leases[s].is_none()))
            .or_else(|| (0..LEASES).filter(|&s| free(s)).min_by_key(|&s| self.leases[s].map(|l| l.until)))
    }

    /// The answer to one BOOTP packet and where it goes, None for one that takes no answer.
    fn answer(&mut self, p: &[u8], now: Instant) -> Option<(Ipv4Addr, Vec<u8>)> {
        if p.len() < 240 || p[0] != 1 || p[1] != 1 || p[2] != 6 || p[236..240] != DHCP_MAGIC {
            return None;
        }
        let mac: [u8; 6] = p[28..34].try_into().ok()?;
        if mac[0] & 1 != 0 || mac == [0; 6] {
            return None;
        }
        let ciaddr = Ipv4Addr::from(<[u8; 4]>::try_from(&p[12..16]).ok()?);
        let gateway = host_of(self.net, 1);
        let kind = *option(p, 53)?.first()?;
        let wanted = option(p, 50).and_then(ipv4);
        let server = option(p, 54).and_then(ipv4);
        if server.is_some_and(|s| s != gateway) {
            return None; // for another server
        }
        let until = |seconds: u64| now + Duration::from_secs(seconds);
        let (reply, slot) = match kind {
            DISCOVER => {
                let slot = self.choose(mac, wanted, now)?;
                // Keep the offer for the request that follows; never shorten a lease the client holds.
                let held = self.leases[slot].filter(|l| l.mac == mac).map(|l| l.until);
                self.leases[slot] = Some(Lease { mac, until: held.map_or(until(30), |h| h.max(until(30))) });
                (OFFER, Some(slot))
            }
            REQUEST => {
                let ip = wanted.or(Some(ciaddr).filter(|ip| !ip.is_unspecified()))?;
                let slot = self.slot_of(ip).filter(|&s| self.leases[s].is_none_or(|l| l.mac == mac || l.until <= now));
                match slot {
                    Some(s) => {
                        for other in (0..LEASES).filter(|&o| o != s) {
                            if self.leases[other].is_some_and(|l| l.mac == mac) {
                                self.leases[other] = None;
                            }
                        }
                        self.leases[s] = Some(Lease { mac, until: until(u64::from(LEASE_SECONDS)) });
                        (ACK, slot)
                    }
                    // An address of another network (or another client's): the client must ask again.
                    None => (NAK, None),
                }
            }
            RELEASE | DECLINE => {
                for l in self.leases.iter_mut().filter(|l| l.is_some_and(|l| l.mac == mac)) {
                    // A declined address is in use by someone unknown: rest it under no client's name.
                    *l = (kind == DECLINE).then(|| Lease { mac: [0; 6], until: until(600) });
                }
                return None;
            }
            INFORM => (ACK, None),
            _ => return None,
        };
        let renewing = reply == ACK && !ciaddr.is_unspecified();
        let to = if renewing { ciaddr } else { Ipv4Addr::BROADCAST };
        Some((to, self.build(p, reply, slot, kind == INFORM)))
    }

    fn build(&self, request: &[u8], kind: u8, slot: Option<usize>, inform: bool) -> Vec<u8> {
        let gateway = host_of(self.net, 1).octets();
        let mut r = vec![0u8; 240];
        r[..3].copy_from_slice(&[2, 1, 6]);
        r[4..8].copy_from_slice(&request[4..8]);
        r[10] = request[10];
        if kind != NAK {
            r[12..16].copy_from_slice(&request[12..16]);
        }
        if let Some(slot) = slot {
            r[16..20].copy_from_slice(&host_of(self.net, slot as u8 + 2).octets());
        }
        r[28..44].copy_from_slice(&request[28..44]);
        r[236..240].copy_from_slice(&DHCP_MAGIC);
        let mut put = |code: u8, data: &[u8]| {
            r.extend_from_slice(&[code, data.len() as u8]);
            r.extend_from_slice(data);
        };
        put(53, &[kind]);
        put(54, &gateway);
        if kind != NAK {
            if !inform {
                put(51, &LEASE_SECONDS.to_be_bytes());
                put(58, &(LEASE_SECONDS / 2).to_be_bytes());
                put(59, &(LEASE_SECONDS / 8 * 7).to_be_bytes());
            }
            put(1, &[255, 255, 255, 240]);
            put(3, &gateway);
            put(6, &gateway);
            put(28, &host_of(self.net, 15).octets());
            // What Android's own hotspot and the iPhone's send so that the client saves data.
            put(43, b"ANDROID_METERED");
        }
        r.push(255);
        r.resize(r.len().max(300), 0);
        r
    }
}

fn option(p: &[u8], code: u8) -> Option<&[u8]> {
    let mut rest = p.get(240..)?;
    loop {
        match *rest.first()? {
            0 => rest = &rest[1..],
            255 => return None,
            c => {
                let len = usize::from(*rest.get(1)?);
                let data = rest.get(2..2 + len)?;
                if c == code {
                    return Some(data);
                }
                rest = &rest[2 + len..];
            }
        }
    }
}

fn ipv4(b: &[u8]) -> Option<Ipv4Addr> {
    Some(Ipv4Addr::from(<[u8; 4]>::try_from(b).ok()?))
}

// ---------------------------------------------------------------- DNS relay

fn nameservers(text: &str) -> Vec<Ipv4Addr> {
    text.lines().filter_map(|l| l.strip_prefix("nameserver ")?.trim().parse().ok()).take(2).collect()
}

/// UDP questions of the clients, asked again from the phone under a new identifier.
#[derive(Default)]
struct Dns {
    pending: HashMap<u16, (SocketAddr, [u8; 2], Instant)>,
}

impl Dns {
    /// Rewrites a question's identifier in place; None drops it.
    fn question(&mut self, q: &mut [u8], from: SocketAddr, id: u16, now: Instant) -> Option<()> {
        // At least a header, and a question rather than an answer.
        if q.len() < 12 || q[2] & 0x80 != 0 {
            return None;
        }
        self.pending.retain(|_, (_, _, at)| now.duration_since(*at) < Duration::from_secs(5));
        if self.pending.len() >= 512 || self.pending.contains_key(&id) {
            return None; // the client asks again
        }
        self.pending.insert(id, (from, [q[0], q[1]], now));
        q[..2].copy_from_slice(&id.to_be_bytes());
        Some(())
    }

    /// Puts the client's identifier back; the first server to answer wins.
    fn reply(&mut self, a: &mut [u8]) -> Option<SocketAddr> {
        if a.len() < 12 || a[2] & 0x80 == 0 {
            return None;
        }
        let (to, id, _) = self.pending.remove(&u16::from_be_bytes([a[0], a[1]]))?;
        a[..2].copy_from_slice(&id);
        Some(to)
    }
}

fn random_u16() -> Option<u16> {
    let mut b = [0u8; 2];
    // SAFETY: getrandom writes at most the two bytes of `b`.
    (unsafe { libc::getrandom(b.as_mut_ptr().cast(), 2, 0) } == 2).then(|| u16::from_ne_bytes(b))
}

/// One DNS connection over TCP (large answers), both directions until either side ends or goes quiet.
fn relay_tcp(client: TcpStream, servers: &[Ipv4Addr]) -> io::Result<()> {
    let quiet = Some(Duration::from_secs(10));
    let server = servers
        .iter()
        .find_map(|&ip| TcpStream::connect_timeout(&SocketAddr::from((ip, 53)), Duration::from_secs(3)).ok())
        .ok_or(io::ErrorKind::NotConnected)?;
    for s in [&client, &server] {
        s.set_read_timeout(quiet)?;
        s.set_write_timeout(quiet)?;
    }
    // A question and its answer at a time, as every stub resolver does.
    let (mut client, mut server) = (client, server);
    loop {
        copy_message(&mut client, &mut server)?;
        copy_message(&mut server, &mut client)?;
    }
}

fn copy_message(from: &mut TcpStream, to: &mut TcpStream) -> io::Result<()> {
    let mut len = [0u8; 2];
    from.read_exact(&mut len)?;
    let mut body = vec![0u8; 2 + usize::from(u16::from_be_bytes(len))];
    body[..2].copy_from_slice(&len);
    from.read_exact(&mut body[2..])?;
    to.write_all(&body)
}

// ---------------------------------------------------------------- hostapd's control socket

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ApEvent {
    Enabled,
    Joined([u8; 6]),
    Left([u8; 6]),
    /// hostapd gave up or ended.
    Lost,
}

fn parse_event(line: &str) -> Option<ApEvent> {
    let text = line.strip_prefix('<')?.split_once('>')?.1;
    let mut words = text.split_ascii_whitespace();
    let name = words.next()?;
    let mac = || {
        let mut out = [0u8; 6];
        let mut parts = words.clone().next()?.split(':');
        for b in &mut out {
            *b = u8::from_str_radix(parts.next()?, 16).ok()?;
        }
        parts.next().is_none().then_some(out)
    };
    match name {
        "AP-ENABLED" => Some(ApEvent::Enabled),
        "AP-DISABLED" | "INTERFACE-DISABLED" => Some(ApEvent::Lost),
        "AP-STA-CONNECTED" => mac().map(ApEvent::Joined),
        "AP-STA-DISCONNECTED" => mac().map(ApEvent::Left),
        _ => None,
    }
}

struct Control {
    sock: UnixDatagram,
    path: String,
}

impl Control {
    fn open(dir: &str, ctrl_dir: &str) -> io::Result<Self> {
        let path = format!("{dir}/client");
        let _ = std::fs::remove_file(&path);
        let sock = UnixDatagram::bind(&path)?;
        let control = Control { sock, path };
        control.sock.connect(format!("{ctrl_dir}/{AP_IFACE}"))?;
        Ok(control)
    }

    fn receive(&self, timeout: Duration) -> io::Result<String> {
        self.sock.set_read_timeout(Some(timeout.max(Duration::from_millis(1))))?;
        let mut buf = [0u8; 4096];
        let n = self.sock.recv(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    }

    /// One command; the events that arrive before its answer go to `events`.
    fn ask(&self, command: &str, events: &mut Vec<ApEvent>) -> io::Result<String> {
        self.sock.send(command.as_bytes())?;
        let end = Instant::now() + Duration::from_secs(2);
        loop {
            let text = self.receive(end.saturating_duration_since(Instant::now()))?;
            if !text.starts_with('<') {
                return Ok(text);
            }
            events.extend(parse_event(&text));
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

// ---------------------------------------------------------------- the access point

/// The worker's doorbell, and whether the session is ending: a start under way is given up at once then, so it never
/// holds the way back to One UI.
#[derive(Clone)]
pub(super) struct Session {
    wake: Arc<OwnedFd>,
    ending: Arc<AtomicBool>,
}

impl Session {
    fn ending(&self) -> bool {
        self.ending.load(Ordering::Acquire)
    }

    fn ring(&self) {
        let one = 1u64;
        // SAFETY: writes the eight bytes of an eventfd's counter.
        unsafe { libc::write(self.wake.as_raw_fd(), (&raw const one).cast(), 8) };
    }

    /// A command that rang is in the queue, which the worker reads before it waits again.
    fn drain(&self) {
        let mut count = 0u64;
        // SAFETY: drains our non-blocking eventfd into a local.
        unsafe { libc::read(self.wake.as_raw_fd(), (&raw mut count).cast(), 8) };
    }
}

/// The phone's side; a fake in the tests. Called on the worker thread only.
pub(super) trait Ap: Send {
    /// Brings the network up, or leaves nothing behind. The channel's frequency.
    fn up(&mut self, req: &Request, station: Station, session: &Session) -> Result<u16, String>;
    fn down(&mut self);
    fn set_hidden(&mut self, hidden: bool) -> Result<(), String>;
    /// Serves the network until `wake` is readable or something happened to a client.
    fn serve(&mut self, wake: RawFd) -> Vec<ApEvent>;
}

/// The access point's network interface: it goes with this value, and with the netlink socket if xnuhost dies.
struct Interface {
    genl: Option<Genl>,
    index: u32,
}

impl Interface {
    fn create(station: &str) -> Result<Self, String> {
        if station == AP_IFACE {
            return Err(format!("{AP_IFACE} is this phone's station"));
        }
        let station = ifindex(station).ok_or("no station interface")?;
        let mut genl = Genl::open_nl80211().ok_or("no nl80211")?;
        if let Some(stale) = ifindex(AP_IFACE) {
            let _ = delete_interface(&mut genl, stale);
        }
        let mut w = nl::Writer::new(64);
        w.u32(NL80211_ATTR_IFINDEX, station)
            .attr(NL80211_ATTR_IFNAME, format!("{AP_IFACE}\0").as_bytes())
            .u32(NL80211_ATTR_IFTYPE, NL80211_IFTYPE_AP)
            .flag(NL80211_ATTR_SOCKET_OWNER);
        genl.call(NL80211_CMD_NEW_INTERFACE, NLM_F_ACK, w.finish().unwrap_or_default(), |_| {})
            .map_err(|e| format!("no access point interface (errno {})", -e))?;
        let index = ifindex(AP_IFACE).ok_or("the access point interface did not appear")?;
        Ok(Interface { genl: Some(genl), index })
    }
}

impl Drop for Interface {
    fn drop(&mut self) {
        if let Some(genl) = &mut self.genl {
            let _ = delete_interface(genl, self.index);
        }
    }
}

struct Running {
    hostapd: Child,
    pidfd: OwnedFd,
    control: Control,
    net: Net,
    /// Last: hostapd is gone before its interface.
    _interface: Interface,
}

struct Net {
    dhcp_sock: UdpSocket,
    dns_sock: UdpSocket,
    dns_tcp: TcpListener,
    upstream: UdpSocket,
    dns: Dns,
}

pub(super) struct PhoneAp {
    hostapd: String,
    station: String,
    dir: String,
    resolv_conf: String,
    coex: Arc<RadioCoex>,
    /// ip_forward before the first start.
    forward: Option<String>,
    dhcp: Option<Dhcp>,
    tcp_relays: Arc<AtomicUsize>,
    running: Option<Running>,
}

impl PhoneAp {
    fn ctrl_dir(&self) -> String {
        format!("{}/ctrl", self.dir)
    }

    fn private_dir(&self) -> io::Result<()> {
        let _ = std::fs::remove_dir_all(&self.dir);
        std::fs::DirBuilder::new().mode(0o700).create(&self.dir)
    }

    fn write_conf(&self, text: &str) -> io::Result<String> {
        let path = format!("{}/hostapd.conf", self.dir);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        f.write_all(text.as_bytes())?;
        Ok(path)
    }

    fn start_on(
        &mut self,
        interface: Interface,
        req: &Request,
        channel: u16,
        net: Ipv4Addr,
        session: &Session,
    ) -> Result<(), String> {
        // The hotspot is IPv4 only: no link-local address of ours to reach the phone's services by.
        // Without it the firewall, which covers IPv4 alone, would leave them open to every client: do not start.
        match std::fs::write(format!("/proc/sys/net/ipv6/conf/{AP_IFACE}/disable_ipv6"), "1") {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("IPv6 stays on: {e}")),
            _ => {} // written, or a kernel without IPv6
        }

        self.private_dir().map_err(|e| format!("private folder: {e}"))?;
        let ctrl_dir = self.ctrl_dir();
        let conf =
            self.write_conf(&hostapd_conf(req, channel, &ctrl_dir)).map_err(|e| format!("configuration: {e}"))?;
        let started = start_hostapd(&self.hostapd, &conf, &self.dir, &ctrl_dir, session);
        // hostapd read it before it said it was up, or it is gone: the key stays nowhere on the disk.
        let _ = std::fs::remove_file(&conf);
        let (mut hostapd, pidfd, control) = started?;
        let services = Net::open(net);
        let dhcp_ok = services.is_ok();
        let applied = dhcp_ok && self.apply(net);
        match services {
            Ok(services) if applied => {
                self.running = Some(Running { hostapd, pidfd, control, net: services, _interface: interface });
                Ok(())
            }
            other => {
                self.unapply();
                end_child(&mut hostapd, &pidfd);
                Err(other
                    .err()
                    .map_or_else(|| "address, route or firewall refused".to_owned(), |e| format!("services: {e}")))
            }
        }
    }

    fn apply(&mut self, net: Ipv4Addr) -> bool {
        for line in up_plan(net) {
            if !run_line(&line) {
                loge!("ikernel: hotspot: refused: {}", line.join(" "));
                return false;
            }
        }
        let before = std::fs::read_to_string(IP_FORWARD).unwrap_or_default();
        if before.trim() != "1" {
            if std::fs::write(IP_FORWARD, "1").is_err() {
                loge!("ikernel: hotspot: cannot turn on forwarding");
                return false;
            }
            self.forward = Some(before.trim().to_owned());
        }
        if self.dhcp.as_ref().is_none_or(|d| d.net != net) {
            self.dhcp = Some(Dhcp::new(net));
        }
        true
    }

    fn unapply(&mut self) {
        if let Some(before) = self.forward.take() {
            let _ = std::fs::write(IP_FORWARD, if before.is_empty() { "0" } else { &before });
        }
        for line in down_plan() {
            run_line(&line);
        }
    }

    fn servers(&self) -> Vec<Ipv4Addr> {
        nameservers(&std::fs::read_to_string(&self.resolv_conf).unwrap_or_default())
    }
}

fn ifindex(name: &str) -> Option<u32> {
    let c = CString::new(name).ok()?;
    // SAFETY: a NUL-terminated name.
    let i = unsafe { libc::if_nametoindex(c.as_ptr()) };
    (i != 0).then_some(i)
}

fn delete_interface(genl: &mut Genl, index: u32) -> Result<(), i32> {
    let mut w = nl::Writer::new(16);
    w.u32(NL80211_ATTR_IFINDEX, index);
    genl.call(NL80211_CMD_DEL_INTERFACE, NLM_F_ACK, w.finish().unwrap_or_default(), |_| {})
}

/// Starts hostapd and waits for its word that the network is up: for the folder and the socket to appear, then for the
/// state. Its own output is not kept (it goes to Android's log) and never holds the key.
fn start_hostapd(
    program: &str,
    conf: &str,
    dir: &str,
    ctrl_dir: &str,
    session: &Session,
) -> Result<(Child, OwnedFd, Control), String> {
    std::fs::DirBuilder::new().mode(0o700).create(ctrl_dir).map_err(|e| format!("control folder: {e}"))?;
    let watch = Watch::new(ctrl_dir).map_err(|e| format!("control folder: {e}"))?;
    let mut cmd = worker_command(program);
    cmd.arg(conf).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: prctl is async-signal-safe. The worker thread that forks lives until the hotspot is down.
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("hostapd: {e}"))?;
    let pidfd = match open_pidfd(&child) {
        Ok(fd) => fd,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("hostapd: {e}"));
        }
    };
    match wait_enabled(&watch, &pidfd, dir, ctrl_dir, session) {
        Ok(control) => Ok((child, pidfd, control)),
        Err(e) => {
            end_child(&mut child, &pidfd);
            Err(e)
        }
    }
}

fn wait_enabled(
    watch: &Watch,
    pidfd: &OwnedFd,
    dir: &str,
    ctrl_dir: &str,
    session: &Session,
) -> Result<Control, String> {
    let end = Instant::now() + UP_TIMEOUT;
    let wait = |fd: RawFd| -> Result<(), String> {
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let mut fds = [pollfd(fd), pollfd(pidfd.as_raw_fd()), pollfd(session.wake.as_raw_fd())];
            let n = xh_core::fd::poll_slice(&mut fds, left.as_millis() as i32, true).map_err(|e| e.to_string())?;
            if session.ending() {
                return Err("the session is ending".to_owned());
            }
            if n == 0 || left.is_zero() {
                return Err("hostapd did not bring the network up in time".to_owned());
            }
            if fds[1].revents != 0 {
                return Err("hostapd ended before the network was up".to_owned());
            }
            if fds[0].revents != 0 {
                return Ok(());
            }
            session.drain();
        }
    };
    let control = loop {
        match Control::open(dir, ctrl_dir) {
            Ok(c) => break c,
            // Not there yet, or there but not bound yet.
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {
                wait(watch.0.as_raw_fd())?;
                watch.drain();
            }
            Err(e) => return Err(format!("hostapd control: {e}")),
        }
    };
    let mut events = Vec::new();
    let said = |e: io::Error| format!("hostapd control: {e}");
    if control.ask("ATTACH", &mut events).map_err(said)?.trim() != "OK" {
        return Err("hostapd refused its events".to_owned());
    }
    // It may have come up before ATTACH.
    let status = control.ask("STATUS", &mut events).map_err(said)?;
    if status.lines().any(|l| l == "state=ENABLED") {
        return Ok(control);
    }
    loop {
        if events.contains(&ApEvent::Enabled) {
            return Ok(control);
        }
        if events.contains(&ApEvent::Lost) {
            return Err("the Wi-Fi driver refused the network".to_owned());
        }
        events.clear();
        wait(control.sock.as_raw_fd())?;
        events.extend(parse_event(&control.receive(Duration::from_millis(1)).map_err(said)?));
    }
}

fn open_pidfd(child: &Child) -> io::Result<OwnedFd> {
    // SAFETY: pidfd_open takes a pid of ours and no flags; the new descriptor is owned here.
    unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0) as RawFd;
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

/// SIGTERM (hostapd says goodbye to its clients), then SIGKILL.
fn end_child(child: &mut Child, pidfd: &OwnedFd) {
    // SAFETY: a child of ours that has not been waited for.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    let mut fds = [pollfd(pidfd.as_raw_fd())];
    if !matches!(xh_core::fd::poll_slice(&mut fds, 2000, true), Ok(1..)) {
        let _ = child.kill();
    }
    let _ = child.wait();
}

/// inotify on a folder: something was created in it.
struct Watch(OwnedFd);

impl Watch {
    fn new(dir: &str) -> io::Result<Self> {
        let path = CString::new(dir)?;
        // SAFETY: a new descriptor owned below, and a NUL-terminated path.
        unsafe {
            let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = OwnedFd::from_raw_fd(fd);
            if libc::inotify_add_watch(fd.as_raw_fd(), path.as_ptr(), libc::IN_CREATE | libc::IN_ATTRIB) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Watch(fd))
        }
    }

    fn drain(&self) {
        let mut buf = [0u8; 1024];
        // SAFETY: reads into our buffer from our non-blocking descriptor.
        while unsafe { libc::read(self.0.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
    }
}

fn pollfd(fd: RawFd) -> libc::pollfd {
    libc::pollfd { fd, events: libc::POLLIN, revents: 0 }
}

/// A socket of the access point alone, whatever else has the same port.
fn ap_socket(kind: i32, addr: Ipv4Addr, port: u16) -> io::Result<OwnedFd> {
    let (on, name) = (1i32, AP_IFACE.as_bytes());
    // SAFETY: a new socket owned below; every option and address is read from live locals of the given size.
    unsafe {
        let fd = libc::socket(libc::AF_INET, kind | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let set = |name: i32, value: *const libc::c_void, len: usize| {
            if libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, name, value, len as libc::socklen_t) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        };
        set(libc::SO_BINDTODEVICE, name.as_ptr().cast(), name.len())?;
        set(libc::SO_REUSEADDR, (&raw const on).cast(), 4)?;
        set(libc::SO_BROADCAST, (&raw const on).cast(), 4)?;
        let mut sa: libc::sockaddr_in = std::mem::zeroed();
        sa.sin_family = libc::AF_INET as libc::sa_family_t;
        sa.sin_port = port.to_be();
        sa.sin_addr.s_addr = u32::from(addr).to_be();
        // The address is given to the interface after the sockets are open.
        libc::setsockopt(fd.as_raw_fd(), libc::IPPROTO_IP, libc::IP_FREEBIND, (&raw const on).cast(), 4);
        if libc::bind(fd.as_raw_fd(), (&raw const sa).cast(), size_of::<libc::sockaddr_in>() as libc::socklen_t) != 0 {
            return Err(io::Error::last_os_error());
        }
        if kind == libc::SOCK_STREAM && libc::listen(fd.as_raw_fd(), 8) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fd)
    }
}

impl Net {
    fn open(net: Ipv4Addr) -> io::Result<Self> {
        let gateway = host_of(net, 1);
        let upstream = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        upstream.set_nonblocking(true)?;
        Ok(Net {
            // 0.0.0.0: a client without an address asks 255.255.255.255.
            dhcp_sock: ap_socket(libc::SOCK_DGRAM, Ipv4Addr::UNSPECIFIED, 67)?.into(),
            dns_sock: ap_socket(libc::SOCK_DGRAM, gateway, 53)?.into(),
            dns_tcp: ap_socket(libc::SOCK_STREAM, gateway, 53)?.into(),
            upstream,
            dns: Dns::default(),
        })
    }
}

impl Ap for PhoneAp {
    fn up(&mut self, req: &Request, station: Station, session: &Session) -> Result<u16, String> {
        let net = network(station.ip);
        // A session that died with its hotspot on left its chains and rule behind.
        self.unapply();
        // A radio with AWDL on it has no room for an access point beside the station.
        if !self.coex.wait_awdl_idle(AWDL_TIMEOUT) {
            loge!("ikernel: hotspot: AWDL is still on the radio");
        }
        let mut why = String::new();
        for channel in channels(req, station.freq_mhz) {
            if session.ending() {
                break;
            }
            match Interface::create(&self.station).and_then(|i| self.start_on(i, req, channel, net, session)) {
                Ok(()) => return Ok(freq_of(channel)),
                Err(e) => {
                    loge!("ikernel: hotspot: channel {channel}: {e}");
                    why = e;
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        Err(why)
    }

    fn down(&mut self) {
        let Some(mut r) = self.running.take() else { return };
        self.unapply();
        end_child(&mut r.hostapd, &r.pidfd);
        drop(r);
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    fn set_hidden(&mut self, hidden: bool) -> Result<(), String> {
        let r = self.running.as_mut().ok_or("not running")?;
        let mut events = Vec::new();
        for command in [format!("SET ignore_broadcast_ssid {}", u8::from(hidden)), "UPDATE_BEACON".to_owned()] {
            let answer = r.control.ask(&command, &mut events).map_err(|e| e.to_string())?;
            if answer.trim() != "OK" {
                return Err(format!("{command}: {}", answer.trim()));
            }
        }
        Ok(())
    }

    fn serve(&mut self, wake: RawFd) -> Vec<ApEvent> {
        let mut events = Vec::new();
        let mut buf = [0u8; 4096];
        while events.is_empty() {
            let Some(r) = self.running.as_mut() else {
                let _ = xh_core::fd::poll_slice(&mut [pollfd(wake)], -1, true);
                return events;
            };
            let n = &r.net;
            let mut fds = [
                pollfd(wake),
                pollfd(r.pidfd.as_raw_fd()),
                pollfd(r.control.sock.as_raw_fd()),
                pollfd(n.dhcp_sock.as_raw_fd()),
                pollfd(n.dns_sock.as_raw_fd()),
                pollfd(n.upstream.as_raw_fd()),
                pollfd(n.dns_tcp.as_raw_fd()),
            ];
            if xh_core::fd::poll_slice(&mut fds, -1, true).is_err() || fds[1].revents != 0 {
                return vec![ApEvent::Lost];
            }
            if fds[0].revents != 0 {
                return events;
            }
            if fds[2].revents != 0 {
                match r.control.receive(Duration::from_millis(1)) {
                    Ok(text) => events.extend(parse_event(&text)),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => return vec![ApEvent::Lost],
                }
            }
            if fds[3].revents != 0 {
                if let (Ok((len, _)), Some(dhcp)) = (r.net.dhcp_sock.recv_from(&mut buf), self.dhcp.as_mut()) {
                    if let Some((to, answer)) = dhcp.answer(&buf[..len], Instant::now()) {
                        let _ = r.net.dhcp_sock.send_to(&answer, (to, 68));
                    }
                }
            }
            if fds[5].revents != 0 {
                if let Ok((len, SocketAddr::V4(from))) = r.net.upstream.recv_from(&mut buf) {
                    let servers = nameservers(&std::fs::read_to_string(&self.resolv_conf).unwrap_or_default());
                    if from.port() == 53 && servers.contains(from.ip()) {
                        if let Some(to) = r.net.dns.reply(&mut buf[..len]) {
                            let _ = r.net.dns_sock.send_to(&buf[..len], to);
                        }
                    }
                }
            }
            if fds[4].revents != 0 {
                if let (Ok((len, from)), Some(id)) = (r.net.dns_sock.recv_from(&mut buf), random_u16()) {
                    if r.net.dns.question(&mut buf[..len], from, id, Instant::now()).is_some() {
                        for ip in nameservers(&std::fs::read_to_string(&self.resolv_conf).unwrap_or_default()) {
                            let _ = r.net.upstream.send_to(&buf[..len], SocketAddrV4::new(ip, 53));
                        }
                    }
                }
            }
            if fds[6].revents != 0 {
                if let Ok((client, _)) = r.net.dns_tcp.accept() {
                    let (busy, servers) = (self.tcp_relays.clone(), self.servers());
                    if client.set_nonblocking(false).is_ok() && busy.fetch_add(1, Ordering::AcqRel) < 8 {
                        let done = busy.clone();
                        let relay = std::thread::Builder::new().name("hotspot-dns".into()).spawn(move || {
                            let _ = relay_tcp(client, &servers);
                            done.fetch_sub(1, Ordering::AcqRel);
                        });
                        if relay.is_err() {
                            busy.fetch_sub(1, Ordering::AcqRel);
                        }
                    } else {
                        busy.fetch_sub(1, Ordering::AcqRel);
                    }
                }
            }
        }
        events
    }
}

impl Drop for PhoneAp {
    fn drop(&mut self) {
        self.down();
    }
}

// ---------------------------------------------------------------- the switch

enum Cmd {
    Start(Request, Station),
    Stop,
    Hidden(bool),
}

#[derive(Default)]
struct Shared {
    phase: AtomicU8,
    clients: AtomicU8,
    hidden: AtomicBool,
}

/// The hotspot's handle in the Wi-Fi control: commands go to one worker thread, which owns the access point.
pub(super) struct Hotspot {
    shared: Arc<Shared>,
    commands: Mutex<Option<Sender<Cmd>>>,
    session: Session,
    worker: Mutex<Option<JoinHandle<()>>>,
}

/// Where the worker reports: an Apple80211 event for iOS.
pub(super) type Post = Box<dyn Fn(u32, &[u8]) + Send>;

impl Hotspot {
    /// `None` on a phone without the vendor's hostapd: iOS is then told the radio cannot share.
    pub(super) fn for_phone(
        station: &str,
        scratch: &str,
        resolv_conf: &str,
        coex: Arc<RadioCoex>,
        post: Post,
    ) -> Option<Self> {
        if !std::path::Path::new(HOSTAPD).is_file() {
            logi!("ikernel: hotspot: no {HOSTAPD}: Personal Hotspot stays unavailable");
            return None;
        }
        let ap = PhoneAp {
            hostapd: HOSTAPD.to_owned(),
            station: station.to_owned(),
            dir: format!("{scratch}/hotspot"),
            resolv_conf: resolv_conf.to_owned(),
            coex,
            forward: None,
            dhcp: None,
            tcp_relays: Arc::default(),
            running: None,
        };
        match Self::start(Box::new(ap), post) {
            Ok(h) => {
                logi!("ikernel: hotspot: ready (off until iOS turns it on)");
                Some(h)
            }
            Err(e) => {
                loge!("ikernel: hotspot: {e}");
                None
            }
        }
    }

    pub(super) fn start(ap: Box<dyn Ap>, post: Post) -> io::Result<Self> {
        // SAFETY: a new eventfd, owned below.
        let wake = unsafe {
            let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            Arc::new(OwnedFd::from_raw_fd(fd))
        };
        let shared = Arc::new(Shared::default());
        let (tx, rx) = channel();
        let session = Session { wake, ending: Arc::default() };
        let (state, own) = (shared.clone(), session.clone());
        let worker = std::thread::Builder::new()
            .name("hotspot".into())
            .spawn(move || Worker { ap, post, shared: state, session: own, clients: Vec::new() }.run(&rx))?;
        Ok(Hotspot { shared, commands: Mutex::new(Some(tx)), session, worker: Mutex::new(Some(worker)) })
    }

    fn send(&self, cmd: Cmd) -> bool {
        let sent = self
            .commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|tx| tx.send(cmd).is_ok());
        self.session.ring();
        sent
    }

    /// From the request on the hotspot counts as starting, so AWDL leaves the radio before the access point needs it.
    pub(super) fn turn_on(&self, req: Request, station: Station) -> bool {
        self.shared.phase.store(STARTING, Ordering::Release);
        let sent = self.send(Cmd::Start(req, station));
        if !sent {
            self.shared.phase.store(OFF, Ordering::Release);
        }
        sent
    }

    pub(super) fn turn_off(&self) -> bool {
        self.send(Cmd::Stop)
    }

    pub(super) fn hide(&self, hidden: bool) -> bool {
        self.send(Cmd::Hidden(hidden))
    }

    pub(super) fn active(&self) -> bool {
        self.shared.phase.load(Ordering::Acquire) != OFF
    }

    /// Operation 21's answer: u8 available, u8 phase, u8 clients, u8 hidden.
    pub(super) fn state(&self) -> [u8; 4] {
        let s = &self.shared;
        [
            1,
            s.phase.load(Ordering::Acquire),
            s.clients.load(Ordering::Acquire),
            u8::from(s.hidden.load(Ordering::Acquire)),
        ]
    }

    /// Takes the network down and ends the worker (the way back to One UI). Idempotent.
    pub(super) fn shutdown(&self) {
        self.session.ending.store(true, Ordering::Release);
        drop(self.commands.lock().unwrap_or_else(PoisonError::into_inner).take());
        self.session.ring();
        if let Some(worker) = self.worker.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Hotspot {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Worker {
    ap: Box<dyn Ap>,
    post: Post,
    shared: Arc<Shared>,
    session: Session,
    clients: Vec<[u8; 6]>,
}

impl Worker {
    fn run(mut self, rx: &Receiver<Cmd>) {
        while !self.session.ending() {
            let cmd = if self.shared.phase.load(Ordering::Acquire) == ON {
                match rx.try_recv() {
                    Ok(cmd) => cmd,
                    Err(TryRecvError::Disconnected) => break,
                    Err(TryRecvError::Empty) => {
                        for ev in self.ap.serve(self.session.wake.as_raw_fd()) {
                            self.event(ev);
                        }
                        self.session.drain();
                        continue;
                    }
                }
            } else {
                match rx.recv() {
                    Ok(cmd) => cmd,
                    Err(_) => break,
                }
            };
            match cmd {
                Cmd::Start(req, station) => self.start(&req, station),
                Cmd::Stop => self.stop("iOS turned it off"),
                Cmd::Hidden(hidden) => self.hide(hidden),
            }
        }
        self.ap.down();
        self.shared.phase.store(OFF, Ordering::Release);
    }

    fn start(&mut self, req: &Request, station: Station) {
        self.ap.down();
        self.forget_clients();
        self.shared.phase.store(STARTING, Ordering::Release);
        self.shared.hidden.store(req.hidden, Ordering::Release);
        match self.ap.up(req, station, &self.session) {
            Ok(freq) => {
                self.shared.phase.store(ON, Ordering::Release);
                logi!("ikernel: hotspot: on at {freq} MHz{}", if req.hidden { ", hidden" } else { "" });
                (self.post)(EVENT_GROUP_STARTED, &[]);
            }
            Err(why) => {
                loge!("ikernel: hotspot: not started: {why}");
                self.shared.phase.store(OFF, Ordering::Release);
                (self.post)(EVENT_MODE_CHANGED, &[]);
            }
        }
    }

    fn stop(&mut self, why: &str) {
        if self.shared.phase.load(Ordering::Acquire) == OFF {
            return;
        }
        self.ap.down();
        self.forget_clients();
        self.shared.phase.store(OFF, Ordering::Release);
        logi!("ikernel: hotspot: off ({why})");
        (self.post)(EVENT_MODE_CHANGED, &[]);
    }

    fn hide(&mut self, hidden: bool) {
        if self.shared.phase.load(Ordering::Acquire) != ON || self.shared.hidden.load(Ordering::Acquire) == hidden {
            return;
        }
        match self.ap.set_hidden(hidden) {
            Ok(()) => {
                self.shared.hidden.store(hidden, Ordering::Release);
                logi!("ikernel: hotspot: {}", if hidden { "hidden" } else { "visible" });
            }
            Err(e) => loge!("ikernel: hotspot: cannot change visibility: {e}"),
        }
    }

    fn event(&mut self, ev: ApEvent) {
        match ev {
            ApEvent::Joined(mac) => {
                if !self.clients.contains(&mac) {
                    self.clients.push(mac);
                }
                self.report(EVENT_STA_ARRIVE, mac);
            }
            ApEvent::Left(mac) => {
                let before = self.clients.len();
                self.clients.retain(|m| *m != mac);
                // hostapd also names a client that never finished the handshake.
                if self.clients.len() != before {
                    self.report(EVENT_STA_LEAVE, mac);
                }
            }
            ApEvent::Lost => self.stop("hostapd ended"),
            ApEvent::Enabled => {}
        }
    }

    /// The payload of STA_ARRIVE and STA_LEAVE: [6] address, 2 pad, u8 clients now, 7 more.
    fn report(&self, event: u32, mac: [u8; 6]) {
        let count = self.clients.len().min(255) as u8;
        self.shared.clients.store(count, Ordering::Release);
        logi!("ikernel: hotspot: a client {}, {count} now", if event == EVENT_STA_ARRIVE { "joined" } else { "left" });
        let mut payload = [0u8; 16];
        payload[..6].copy_from_slice(&mac);
        payload[8] = count;
        (self.post)(event, &payload);
    }

    fn forget_clients(&mut self) {
        self.clients.clear();
        self.shared.clients.store(0, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::RecvTimeoutError;

    fn wire(key_kind: u8, key: &[u8], ssid: &[u8], channel: u16, flags: u32) -> Vec<u8> {
        let mut b = vec![0u8; START_LEN];
        b[0] = START_VERSION;
        b[2] = key_kind;
        b[3] = key.len() as u8;
        b[4] = ssid.len() as u8;
        b[6..8].copy_from_slice(&channel.to_le_bytes());
        b[8..12].copy_from_slice(&flags.to_le_bytes());
        b[12..12 + ssid.len()].copy_from_slice(ssid);
        b[44..44 + key.len()].copy_from_slice(key);
        b
    }

    fn request(channel: u16) -> Request {
        Request { ssid: b"a phone".to_vec(), key: Key::Pmk([7; 32]), hidden: false, channel, five_ghz: channel > 14 }
    }

    #[test]
    fn start_request_takes_only_whole_and_safe_values() {
        let r = Request::decode(&wire(2, &[0xab; 32], b"caf\xc3\xa9", 6, 0xa)).unwrap();
        assert!(r.ssid == b"caf\xc3\xa9" && r.key == Key::Pmk([0xab; 32]) && !r.five_ghz && r.channel == 6);
        assert!(Request::decode(&wire(1, b"eight888", b"x", 44, 0x410)).unwrap().five_ghz);
        // A line break in the passphrase would add a line to hostapd's configuration.
        for bad in [
            wire(1, b"eight888\nssid=y", b"x", 6, 0),
            wire(1, b"seven77", b"x", 6, 0),
            wire(2, &[1; 31], b"x", 6, 0),
            wire(0, b"", b"", 6, 0),
            wire(0, b"key", b"x", 6, 0),
            wire(3, b"", b"x", 6, 0),
            wire(0, b"", b"x", 6, 0)[..100].to_vec(),
        ] {
            assert!(Request::decode(&bad).is_none());
        }
        let mut long = wire(0, b"", b"x", 6, 0);
        long[4] = 33;
        assert!(Request::decode(&long).is_none());
    }

    #[test]
    fn channel_follows_the_station_only_in_the_band_ios_asked_for() {
        assert_eq!(channels(&request(149), 5180), [36, 149, 6]);
        assert_eq!(channels(&request(6), 5180), [6]);
        assert_eq!(channels(&request(1), 2462), [11, 1, 6]);
        // Radar channels and 6 GHz: the station cannot be followed.
        assert_eq!(channels(&request(149), 5500), [149, 6]);
        assert_eq!(channels(&request(149), 5955), [149, 6]);
        assert_eq!(channels(&request(100), 0), [44, 6]);
        assert_eq!((channel_of(5745), freq_of(149), freq_of(6), channel_of(2437)), (Some(149), 5745, 2437, Some(6)));
    }

    #[test]
    fn hostapd_configuration_is_wpa2_and_hex() {
        let c = hostapd_conf(&request(149), 149, "/s/ctrl");
        for line in [
            "interface=swlan0",
            "ssid2=612070686f6e65",
            "hw_mode=a",
            "channel=149",
            "ieee80211ac=1",
            "vht_oper_centr_freq_seg0_idx=155",
            "ht_capab=[HT40+][SHORT-GI-40]",
            "wpa=2",
            "rsn_pairwise=CCMP",
            "ignore_broadcast_ssid=0",
            &format!("wpa_psk={}", "07".repeat(32)),
        ] {
            assert!(c.lines().any(|l| l == line), "{line}");
        }
        let mut open = request(6);
        open.key = Key::Open;
        open.hidden = true;
        let c = hostapd_conf(&open, 6, "/s/ctrl");
        assert!(c.contains("hw_mode=g\n") && c.contains("ignore_broadcast_ssid=1\n") && !c.contains("wpa"));
    }

    #[test]
    fn every_firewall_and_route_change_is_undone() {
        let up = up_plan(network(None));
        let down = down_plan();
        let has =
            |words: &[&str]| down.iter().any(|l| l.iter().map(String::as_str).collect::<Vec<_>>().ends_with(words));
        for line in &up {
            assert!(line[0] == "ip" || line[0] == "iptables");
            let at = |w: &str| line.iter().position(|x| x == w);
            if let Some(i) = at("-I") {
                // "-I CHAIN 1 rest" is undone by "-D CHAIN rest".
                let mut undo = vec!["-D", line[i + 1].as_str()];
                undo.extend(line[i + 3..].iter().map(String::as_str));
                assert!(has(&undo), "{line:?}");
            } else if let Some(i) = at("-N") {
                assert!(has(&["-F", &line[i + 1]]) && has(&["-X", &line[i + 1]]), "{line:?}");
            }
        }
        assert!(down.iter().any(|l| l.join(" ") == "ip -4 rule del to 172.20.10.0/28 lookup 210 pref 16013"));
        assert!(up.iter().any(|l| l.join(" ") == "ip -4 rule add to 172.20.10.0/28 lookup 210 pref 16013"));
        // A phone that is itself a client of an iPhone's hotspot uses the next network.
        assert_eq!(network(Some(Ipv4Addr::new(172, 20, 10, 3))), Ipv4Addr::new(172, 20, 11, 0));
        assert_eq!(host_of(network(None), 1), Ipv4Addr::new(172, 20, 10, 1));
    }

    fn dhcp(kind: u8, mac: u8, wanted: Option<Ipv4Addr>, server: Option<Ipv4Addr>, ciaddr: Ipv4Addr) -> Vec<u8> {
        let mut p = vec![0u8; 240];
        p[..3].copy_from_slice(&[1, 1, 6]);
        p[4..8].copy_from_slice(&[9, 8, 7, mac]);
        p[12..16].copy_from_slice(&ciaddr.octets());
        p[28..34].copy_from_slice(&[2, 0, 0, 0, 0, mac]);
        p[236..240].copy_from_slice(&DHCP_MAGIC);
        p.extend_from_slice(&[53, 1, kind, 0]);
        for (code, ip) in [(50, wanted), (54, server)] {
            if let Some(ip) = ip {
                p.extend_from_slice(&[code, 4]);
                p.extend_from_slice(&ip.octets());
            }
        }
        p.push(255);
        p
    }

    fn given(reply: &[u8]) -> (u8, Ipv4Addr) {
        (option(reply, 53).unwrap()[0], Ipv4Addr::new(reply[16], reply[17], reply[18], reply[19]))
    }

    #[test]
    fn dhcp_gives_keeps_refuses_and_reuses_addresses() {
        let none = Ipv4Addr::UNSPECIFIED;
        let ip = |n| Ipv4Addr::new(172, 20, 10, n);
        let mut d = Dhcp::new(network(None));
        let t = Instant::now();
        let (to, offer) = d.answer(&dhcp(DISCOVER, 1, None, None, none), t).unwrap();
        assert_eq!((to, given(&offer)), (Ipv4Addr::BROADCAST, (OFFER, ip(2))));
        assert_eq!(offer[4..8], [9, 8, 7, 1]);
        let (_, ack) = d.answer(&dhcp(REQUEST, 1, Some(ip(2)), Some(ip(1)), none), t).unwrap();
        assert_eq!(given(&ack), (ACK, ip(2)));
        assert_eq!(option(&ack, 1).unwrap(), [255, 255, 255, 240]);
        assert_eq!(
            (option(&ack, 3).unwrap(), option(&ack, 6).unwrap()),
            (&[172, 20, 10, 1][..], &[172, 20, 10, 1][..])
        );
        assert_eq!(option(&ack, 51).unwrap(), LEASE_SECONDS.to_be_bytes());
        // A renewal is answered to the address itself, a second client gets another one.
        let (to, ack) = d.answer(&dhcp(REQUEST, 1, None, None, ip(2)), t).unwrap();
        assert_eq!((to, given(&ack)), (ip(2), (ACK, ip(2))));
        assert_eq!(given(&d.answer(&dhcp(DISCOVER, 2, Some(ip(2)), None, none), t).unwrap().1), (OFFER, ip(3)));
        // Another client's address and one of another network are refused, another server's request is not ours.
        assert_eq!(given(&d.answer(&dhcp(REQUEST, 2, Some(ip(2)), None, none), t).unwrap().1), (NAK, none));
        let elsewhere = Ipv4Addr::new(192, 168, 1, 5);
        assert_eq!(given(&d.answer(&dhcp(REQUEST, 2, Some(elsewhere), None, none), t).unwrap().1).0, NAK);
        assert!(d.answer(&dhcp(REQUEST, 2, Some(ip(3)), Some(elsewhere), none), t).is_none());
        // Every address is given out once; then an expired one is.
        for mac in 3..=LEASES as u8 {
            let want = given(&d.answer(&dhcp(DISCOVER, mac, None, None, none), t).unwrap().1).1;
            assert_eq!(given(&d.answer(&dhcp(REQUEST, mac, Some(want), None, none), t).unwrap().1).0, ACK);
        }
        let later = t + Duration::from_secs(60);
        // Client 2 never requested its offer: that one is free after 30 s, the others are held.
        assert_eq!(given(&d.answer(&dhcp(DISCOVER, 60, None, None, none), later).unwrap().1), (OFFER, ip(3)));
        assert!(d.answer(&dhcp(DISCOVER, 61, None, None, none), later).is_none());
        assert!(d.answer(&dhcp(RELEASE, 1, None, None, ip(2)), later).is_none());
        assert_eq!(given(&d.answer(&dhcp(DISCOVER, 61, None, None, none), later).unwrap().1), (OFFER, ip(2)));
    }

    #[test]
    fn dhcp_survives_short_and_malformed_packets() {
        let mut d = Dhcp::new(network(None));
        let good = dhcp(DISCOVER, 1, None, None, Ipv4Addr::UNSPECIFIED);
        for len in 0..good.len() {
            let _ = d.answer(&good[..len], Instant::now());
        }
        let mut cut = good.clone();
        let end = cut.len() - 1;
        cut.truncate(end);
        cut.extend_from_slice(&[50, 200, 1]);
        assert_eq!(option(&cut, 50), None);
        assert_eq!(option(&cut, 53), Some(&[DISCOVER][..]));
    }

    #[test]
    fn dns_answers_go_back_to_the_client_that_asked() {
        let mut dns = Dns::default();
        let t = Instant::now();
        let (a, b): (SocketAddr, SocketAddr) =
            ("172.20.10.2:5000".parse().unwrap(), "172.20.10.3:5000".parse().unwrap());
        let question = |id: u8| [id, id, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        let (mut qa, mut qb) = (question(1), question(1));
        assert!(dns.question(&mut qa, a, 100, t).is_some() && dns.question(&mut qb, b, 200, t).is_some());
        assert_eq!((qa[..2].to_vec(), qb[..2].to_vec()), (vec![0, 100], vec![0, 200]));
        assert!(dns.question(&mut question(3), a, 100, t).is_none(), "an identifier in use");
        assert!(dns.reply(&mut qa).is_none(), "a question is not an answer");
        qb[2] = 0x81;
        assert_eq!(dns.reply(&mut qb), Some(b));
        assert_eq!(qb[..2], [1, 1]);
        assert!(dns.reply(&mut qb).is_none(), "the second server's answer");
        assert_eq!(
            nameservers("# x\nnameserver 10.0.0.1\nnameserver ::1\nnameserver 10.0.0.2\nnameserver 10.0.0.3\n"),
            [Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 2)]
        );
    }

    #[test]
    fn hostapd_events_are_read() {
        let mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0xff];
        assert_eq!(parse_event("<3>AP-ENABLED "), Some(ApEvent::Enabled));
        assert_eq!(parse_event("<3>AP-STA-CONNECTED 02:11:22:33:44:ff keyid=x"), Some(ApEvent::Joined(mac)));
        assert_eq!(parse_event("<3>AP-STA-DISCONNECTED 02:11:22:33:44:ff"), Some(ApEvent::Left(mac)));
        assert_eq!(parse_event("<3>AP-STA-CONNECTED 02:11:22"), None);
        assert_eq!(parse_event("OK\n"), None);
    }

    /// Ups at 2437 MHz unless told to refuse; hands out the queued events one wait at a time.
    struct FakeAp {
        refuse: bool,
        calls: Sender<String>,
        events: Receiver<ApEvent>,
    }

    impl Ap for FakeAp {
        fn up(&mut self, _: &Request, station: Station, _: &Session) -> Result<u16, String> {
            self.calls.send(format!("up {}", station.freq_mhz)).unwrap();
            if self.refuse {
                Err("refused".into())
            } else {
                Ok(2437)
            }
        }
        fn down(&mut self) {
            let _ = self.calls.send("down".into());
        }
        fn set_hidden(&mut self, hidden: bool) -> Result<(), String> {
            self.calls.send(format!("hidden {hidden}")).unwrap();
            Ok(())
        }
        fn serve(&mut self, wake: RawFd) -> Vec<ApEvent> {
            // The worker may have taken this event's ring together with an earlier one.
            let early: Vec<_> = self.events.try_iter().collect();
            if !early.is_empty() {
                return early;
            }
            xh_core::fd::poll_slice(&mut [pollfd(wake)], -1, true).unwrap();
            self.events.try_iter().collect()
        }
    }

    type Posted = Receiver<(u32, Vec<u8>)>;

    fn fake(refuse: bool) -> (Hotspot, Receiver<String>, Sender<ApEvent>, Posted) {
        let (calls_tx, calls) = channel();
        let (events, events_rx) = channel();
        let (post_tx, posted) = channel();
        let ap = FakeAp { refuse, calls: calls_tx, events: events_rx };
        let post = Box::new(move |code: u32, data: &[u8]| {
            let _ = post_tx.send((code, data.to_vec()));
        });
        (Hotspot::start(Box::new(ap), post).unwrap(), calls, events, posted)
    }

    const SOON: Duration = Duration::from_secs(5);

    #[test]
    fn the_switch_reports_start_clients_visibility_and_stop() {
        let (h, calls, events, posted) = fake(false);
        assert_eq!(h.state(), [1, OFF, 0, 0]);
        assert!(h.turn_on(request(6), Station { freq_mhz: 5180, ip: None }) && h.active());
        assert_eq!(posted.recv_timeout(SOON).unwrap(), (EVENT_GROUP_STARTED, vec![]));
        assert_eq!(h.state()[1], ON);
        let mac = [2, 0, 0, 0, 0, 9];
        for (event, code, count) in [
            (ApEvent::Joined(mac), EVENT_STA_ARRIVE, 1),
            (ApEvent::Joined([2, 0, 0, 0, 0, 8]), EVENT_STA_ARRIVE, 2),
            (ApEvent::Left(mac), EVENT_STA_LEAVE, 1),
        ] {
            events.send(event).unwrap();
            h.session.ring();
            let (got, data) = posted.recv_timeout(SOON).unwrap();
            assert_eq!((got, data.len(), data[8]), (code, 16, count));
            assert_eq!(h.state()[2], count);
        }
        // A client that never joined leaves silently; showing what is already shown changes nothing.
        events.send(ApEvent::Left(mac)).unwrap();
        assert!(h.hide(false) && h.hide(true) && h.turn_off());
        assert_eq!(posted.recv_timeout(SOON).unwrap(), (EVENT_MODE_CHANGED, vec![]));
        assert_eq!(h.state(), [1, OFF, 0, 1]);
        h.shutdown();
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), ["down", "up 5180", "hidden true", "down", "down"]);
        assert!(!h.turn_on(request(6), Station::default()) && !h.active(), "after the end nothing starts");
    }

    /// A program that behaves like hostapd on its control socket: this test binary, started again on
    /// [`fake_hostapd`].
    fn fake_program(dir: &std::path::Path) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("hostapd");
        let exe = std::env::current_exe().unwrap();
        let name = "ikernel_host::hotspot::tests::fake_hostapd";
        let text = format!("#!/bin/sh\nFAKE_HOSTAPD=\"$1\" exec {} --exact {name} --nocapture\n", exe.display());
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn fake_hostapd() {
        let Ok(conf) = std::env::var("FAKE_HOSTAPD") else { return };
        let conf = std::fs::read_to_string(conf).unwrap();
        let value = |k: &str| conf.lines().find_map(|l| l.strip_prefix(k)).unwrap().to_owned();
        if value("channel=") == "11" {
            return; // a channel it refuses
        }
        let sock = UnixDatagram::bind(format!("{}/{}", value("ctrl_interface="), value("interface="))).unwrap();
        let mut buf = [0u8; 256];
        loop {
            let (n, from) = sock.recv_from(&mut buf).unwrap();
            let to = from.as_pathname().unwrap();
            let say = |text: &str| sock.send_to(text.as_bytes(), to).unwrap();
            match &buf[..n] {
                b"STATUS" => {
                    // The event overtakes the answer, as it may on a phone.
                    say("<3>AP-ENABLED ");
                    say("state=HT_SCAN\nphy=phy0\n");
                }
                b"UPDATE_BEACON" => {
                    say("<3>AP-STA-CONNECTED 02:00:00:00:00:09");
                    say("OK\n");
                }
                b"ATTACH" | b"SET ignore_broadcast_ssid 1" => {
                    say("OK\n");
                }
                _ => {
                    say("FAIL\n");
                }
            }
        }
    }

    fn phone_ap(name: &str) -> (std::path::PathBuf, PhoneAp) {
        let base = std::env::temp_dir().join(format!("hs-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let ap = PhoneAp {
            hostapd: fake_program(&base),
            station: "none".into(),
            dir: base.join("run").to_string_lossy().into_owned(),
            resolv_conf: base.join("resolv.conf").to_string_lossy().into_owned(),
            coex: Arc::default(),
            forward: None,
            dhcp: None,
            tcp_relays: Arc::default(),
            running: None,
        };
        (base, ap)
    }

    fn session() -> Session {
        // SAFETY: a new eventfd, owned at once.
        let wake = unsafe { OwnedFd::from_raw_fd(libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK)) };
        Session { wake: Arc::new(wake), ending: Arc::default() }
    }

    #[test]
    fn a_station_named_like_the_access_point_is_never_deleted() {
        assert!(Interface::create(AP_IFACE).err().unwrap().contains("station"));
    }

    #[test]
    fn hostapd_is_started_followed_and_ended() {
        let (base, ap) = phone_ap("ctl");
        let start = |channel: u16, session: &Session| {
            ap.private_dir().unwrap();
            let conf = ap.write_conf(&hostapd_conf(&request(channel), channel, &ap.ctrl_dir())).unwrap();
            start_hostapd(&ap.hostapd, &conf, &ap.dir, &ap.ctrl_dir(), session)
        };
        let (mut child, pidfd, control) = start(6, &session()).ok().unwrap();
        let mut events = Vec::new();
        assert_eq!(control.ask("SET ignore_broadcast_ssid 1", &mut events).unwrap(), "OK\n");
        assert_eq!(control.ask("UPDATE_BEACON", &mut events).unwrap(), "OK\n");
        assert_eq!(events, [ApEvent::Joined([2, 0, 0, 0, 0, 9])]);
        end_child(&mut child, &pidfd);
        assert!(control.ask("STATUS", &mut events).is_err());
        assert_eq!(start(11, &session()).err().unwrap(), "hostapd ended before the network was up");
        // The way back to One UI does not wait for a network that is still starting.
        let ending = session();
        ending.ending.store(true, Ordering::Release);
        ending.ring();
        assert_eq!(start(6, &ending).err().unwrap(), "the session is ending");
        let _ = std::fs::remove_dir_all(base);
    }

    fn sh(line: &str) -> String {
        let out = std::process::Command::new("sh").args(["-c", line]).output().unwrap();
        assert!(out.status.success(), "{line}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// Runs `f` with this thread in the named network namespace.
    fn inside<R: Send>(ns: &str, f: impl FnOnce() -> R + Send) -> R {
        let file = std::fs::File::open(format!("/run/netns/{ns}")).unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                // SAFETY: moves only this new thread to a namespace that `file` keeps alive.
                assert_eq!(unsafe { libc::setns(file.as_raw_fd(), libc::CLONE_NEWNET) }, 0);
                f()
            })
            .join()
            .unwrap()
        })
    }

    /// The whole network side against the kernel: a client in a namespace of its own gets an address, resolves a name
    /// and reaches a server beyond the phone through the NAT; nothing else is open, and nothing is left afterwards.
    /// Needs root with every capability, ip, iptables and busybox: `cargo test -p xnuhost hotspot -- --ignored`.
    #[test]
    #[ignore = "needs root, network namespaces and iptables"]
    fn a_client_is_served_through_the_kernel() {
        let quick = Duration::from_secs(2);
        sh("ip netns add hsclient; ip netns add hsworld
            ip link add swlan0 type veth peer name c0 netns hsclient; ip link set swlan0 up
            ip link add hsup type veth peer name w0 netns hsworld; ip addr add 10.98.0.1/24 dev hsup; ip link set hsup up
            ip netns exec hsclient ip link set lo up; ip netns exec hsclient ip link set c0 up
            ip netns exec hsworld ip addr add 10.98.0.2/24 dev w0; ip netns exec hsworld ip link set w0 up
            ip netns exec hsworld ip route add 172.20.10.0/28 via 10.98.0.1
            echo 0 > /proc/sys/net/ipv4/ip_forward");
        let look = || {
            sh("iptables -S; iptables -t nat -S; iptables -t mangle -S; ip -4 rule; ip -4 route show table all; cat /proc/sys/net/ipv4/ip_forward")
        };
        sh("iptables -t nat -S; iptables -t mangle -S");
        let before = look();

        let (base, mut ap) = phone_ap("net");
        std::fs::write(&ap.resolv_conf, "nameserver 10.98.0.2\n").unwrap();
        let session = session();
        let interface = Interface { genl: None, index: 0 };
        let net = network(None);
        ap.start_on(interface, &request(6), 6, net, &session).unwrap();
        assert!(!base.join("run/hostapd.conf").exists(), "the key is not left on the disk");

        let web = inside("hsworld", || TcpListener::bind("10.98.0.2:80").unwrap());
        let dns = inside("hsworld", || UdpSocket::bind("10.98.0.2:53").unwrap());
        let dns_tcp = inside("hsworld", || TcpListener::bind("10.98.0.2:53").unwrap());
        let phone_service = TcpListener::bind("0.0.0.0:8080").unwrap();
        let wake = session.wake.as_raw_fd();
        std::thread::scope(|s| {
            s.spawn(|| ap.serve(wake));
            s.spawn(|| {
                let mut b = [0u8; 64];
                let (n, from) = dns.recv_from(&mut b).unwrap();
                b[2] |= 0x80;
                dns.send_to(&b[..n], from).unwrap();
            });
            s.spawn(|| {
                let (mut c, _) = dns_tcp.accept().unwrap();
                let mut b = [0u8; 5];
                c.read_exact(&mut b).unwrap();
                c.write_all(&b).unwrap();
            });
            let web = s.spawn(move || web.accept().unwrap().1);

            std::fs::write(
                base.join("lease"),
                "#!/bin/sh\n[ \"$1\" = bound ] || exit 0\n\
                ip addr add $ip/$mask dev $interface; ip route add default via $router; echo $ip $mask $router $dns\n",
            )
            .unwrap();
            let lease = sh(&format!(
                "chmod 755 {0}/lease; ip netns exec hsclient busybox udhcpc -i c0 -n -q -f -s {0}/lease 2>/dev/null",
                base.display()
            ));
            assert_eq!(lease.trim(), "172.20.10.2 28 172.20.10.1 172.20.10.1");
            inside("hsclient", || {
                let q = UdpSocket::bind("172.20.10.2:0").unwrap();
                q.set_read_timeout(Some(quick)).unwrap();
                let question = [7, 9, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
                q.send_to(&question, "172.20.10.1:53").unwrap();
                let mut b = [0u8; 64];
                let n = q.recv(&mut b).unwrap();
                assert_eq!(b[..n], [7, 9, 0x81, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
                let mut t = TcpStream::connect("172.20.10.1:53").unwrap();
                t.write_all(&[0, 3, 1, 2, 3]).unwrap();
                t.read_exact(&mut b[..5]).unwrap();
                assert_eq!(b[..5], [0, 3, 1, 2, 3]);
                TcpStream::connect_timeout(&"10.98.0.2:80".parse().unwrap(), quick).unwrap();
                let phone = TcpStream::connect_timeout(&"172.20.10.1:8080".parse().unwrap(), quick);
                assert!(phone.is_err(), "the phone's own services stay closed");
            });
            assert_eq!(web.join().unwrap().ip().to_string(), "10.98.0.1", "seen as the phone");
            let client = inside("hsclient", || TcpListener::bind("172.20.10.2:81").unwrap());
            inside("hsworld", || {
                assert!(TcpStream::connect_timeout(&"172.20.10.2:81".parse().unwrap(), quick).is_err());
            });
            drop(client);
            session.ring();
        });
        drop(phone_service);
        ap.down();
        let clean = |s: &str| s.lines().filter(|l| !l.contains("swlan0")).map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(clean(&look()), clean(&before));
        assert!(!base.join("run").exists());
        sh("ip link del swlan0; ip link del hsup; ip netns del hsclient; ip netns del hsworld");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_refused_start_and_a_lost_hostapd_read_as_off() {
        let (h, _calls, _events, posted) = fake(true);
        h.turn_on(request(6), Station::default());
        assert_eq!(posted.recv_timeout(SOON).unwrap(), (EVENT_MODE_CHANGED, vec![]));
        assert!(!h.active());
        h.turn_off();
        h.shutdown();
        assert_eq!(posted.recv_timeout(Duration::from_millis(1)), Err(RecvTimeoutError::Disconnected));

        let (h, _calls, events, posted) = fake(false);
        h.turn_on(request(6), Station::default());
        assert_eq!(posted.recv_timeout(SOON).unwrap().0, EVENT_GROUP_STARTED);
        events.send(ApEvent::Lost).unwrap();
        h.session.ring();
        assert_eq!(posted.recv_timeout(SOON).unwrap().0, EVENT_MODE_CHANGED);
        assert!(!h.active());
    }
}
