//! Static IPv4 and IPv6 firewall rules of the emulated NAC head unit.
//!
//! `iptables.service` (`usr/bin/iptables_load.sh`) restores every `*.rules` file under
//! `/var/oip/iptables` with `iptables-restore` and under `/var/oip/ip6tables` with
//! `ip6tables-restore`, and triggers `recovery@iptables:1` when either folder has none. Because
//! `early-init-sub1.sh` bind-mounts the `rwdata` UBI volume's `var` over `/var`, these files live
//! on [`Partition::RW_DATA`](crate::Partition::RW_DATA) under `var/oip/`.
//!
//! The declarative table below models the real unit's effective firewall in its rooted state:
//! - IPv4 `nat` is empty with `ACCEPT` policies; `mangle` is intentionally omitted so ConnMan
//!   installs and owns its `connman-INPUT` / `connman-POSTROUTING` `CONNMARK` chains at runtime.
//! - IPv4 `filter` defaults to `DROP` on `INPUT`, `FORWARD` and `OUTPUT`, with an empty
//!   `syn_flood` chain matching the unit's live `iptables-save` (its multi-file boot reload
//!   re-declares `:syn_flood - [0:0]` across files, clearing the chain body).
//! - Rooted SSH access (TCP 22) is accepted without interface restriction; temporary exploit
//!   rules (port 31337) are never installed.
//! - Inbound ATB MQTT (TCP 1883 on `usb+`) accepts both the European ATB address
//!   (`192.168.193.2`) and the alternate ATB address (`172.31.254.254`), matching the unit.
//! - DLT (TCP 3490) is rejected before the loopback allowance, matching the unit.
//! - IPv6 `filter` defaults to `DROP` on all chains with an empty `syn_flood` chain and no
//!   allowances.

use std::fmt::{self, Write as _};
use std::net::Ipv4Addr;

use crate::layout::{Attr, Layout};

/// File name written into both `var/oip/iptables/` and `var/oip/ip6tables/`.
pub const RULES_FILE: &str = "nac-emu.rules";

/// European telematics box (ATB2/ATB3) link address assigned to the head unit on `usb0`.
const ATB_EU_ADDRESS: Ipv4Addr = Ipv4Addr::new(192, 168, 193, 2);
/// Alternate telematics box link address accepted by the unit's MQTT rule.
const ATB_ALT_ADDRESS: Ipv4Addr = Ipv4Addr::new(172, 31, 254, 254);
const SSDP_MULTICAST: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
/// DNS wire encoding of `ipv4.connman.net.` matched by Boyer-Moore to suppress ConnMan probes.
const CONNMAN_PROBE_DNS_HEX: &str = "|046970763407636f6e6e6d616e036e657400|";

const EPHEMERAL: Ports = Ports::Range(1024, 65535);
const DHCP: Ports = Ports::Range(67, 68);
const MSEARCH: Ports = Ports::Range(1901, 1906);

#[derive(Clone, Copy)]
enum Chain {
    Input,
    Forward,
    Output,
}

impl Chain {
    const fn name(self) -> &'static str {
        match self {
            Self::Input => "INPUT",
            Self::Forward => "FORWARD",
            Self::Output => "OUTPUT",
        }
    }

    const fn iface_flag(self) -> &'static str {
        match self {
            Self::Output => "-o",
            Self::Input | Self::Forward => "-i",
        }
    }
}

#[derive(Clone, Copy)]
enum Iface {
    Loopback,
    Usb,
    Eth0,
}

impl Iface {
    const fn name(self) -> &'static str {
        match self {
            Self::Loopback => "lo",
            Self::Usb => "usb+",
            Self::Eth0 => "eth0",
        }
    }
}

#[derive(Clone, Copy)]
enum Ports {
    Port(u16),
    Range(u16, u16),
}

impl fmt::Display for Ports {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Port(p) => write!(f, "{p}"),
            Self::Range(a, b) => write!(f, "{a}:{b}"),
        }
    }
}

#[derive(Clone, Copy)]
struct TcpFlags {
    negated: bool,
    mask: &'static str,
    comp: &'static str,
}

const SYN_ONLY: TcpFlags = TcpFlags { negated: false, mask: "FIN,SYN,RST,ACK", comp: "SYN" };
const NOT_SYN: TcpFlags = TcpFlags { negated: true, mask: "FIN,SYN,RST,ACK", comp: "SYN" };

#[derive(Clone, Copy)]
enum Protocol {
    Any,
    Tcp { sport: Option<Ports>, dport: Option<Ports>, flags: Option<TcpFlags> },
    Udp { sport: Option<Ports>, dport: Option<Ports> },
    Icmp { icmp_type: u8 },
}

#[derive(Clone, Copy)]
enum States {
    Any,
    Invalid,
    New,
    Established,
    NewEst,
    RelEst,
    NewRelEst,
}

impl States {
    const fn as_str(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::Invalid => Some("INVALID"),
            Self::New => Some("NEW"),
            Self::Established => Some("ESTABLISHED"),
            Self::NewEst => Some("NEW,ESTABLISHED"),
            Self::RelEst => Some("RELATED,ESTABLISHED"),
            Self::NewRelEst => Some("NEW,RELATED,ESTABLISHED"),
        }
    }
}

#[derive(Clone, Copy)]
enum Extra {
    None,
    Limit { rate: &'static str, burst: u32 },
    ConnLimit(u32),
    Owner(&'static str),
    DnsHex(&'static str),
}

#[derive(Clone, Copy)]
enum Target {
    Accept,
    Drop,
    Reject,
    SynFlood,
}

#[derive(Clone, Copy)]
struct Rule {
    chain: Chain,
    iface: Option<Iface>,
    dest: Option<Ipv4Addr>,
    proto: Protocol,
    states: States,
    extra: Extra,
    target: Target,
}

const fn rule(
    chain: Chain,
    iface: Option<Iface>,
    dest: Option<Ipv4Addr>,
    proto: Protocol,
    states: States,
    extra: Extra,
    target: Target,
) -> Rule {
    Rule { chain, iface, dest, proto, states, extra, target }
}

const fn tcp(sport: Option<Ports>, dport: Option<Ports>, flags: Option<TcpFlags>) -> Protocol {
    Protocol::Tcp { sport, dport, flags }
}

const fn udp(sport: Option<Ports>, dport: Option<Ports>) -> Protocol {
    Protocol::Udp { sport, dport }
}

const fn bogus_tcp(mask: &'static str, comp: &'static str) -> Rule {
    rule(
        Chain::Input,
        None,
        None,
        tcp(None, None, Some(TcpFlags { negated: false, mask, comp })),
        States::Any,
        Extra::None,
        Target::Drop,
    )
}

use Chain::{Forward as Fwd, Input as In, Output as Out};
use Extra as Ex;
use Iface::{Eth0, Loopback as Lo, Usb};
use Ports::Port;
use States as St;
use Target::{Accept, Drop, Reject, SynFlood};

/// Ordered IPv4 `filter` rules modelling the rooted head unit's effective firewall.
const IPV4_FILTER_RULES: &[Rule] = &[
    // --- INPUT ---
    // Rooted SSH (open-my-nac accepts TCP 22 in any state in both directions; no 31337 leftovers).
    rule(In, None, None, tcp(None, Some(Port(22)), None), St::Any, Ex::None, Accept),
    // Early DHCP exchange.
    rule(In, None, None, udp(Some(DHCP), Some(DHCP)), St::Any, Ex::None, Accept),
    // Disabled tool ports: RPC (111), NFS (2049), DLT (3490, rejected before loopback as on unit).
    rule(In, None, None, tcp(Some(Port(111)), None, None), St::NewRelEst, Ex::None, Reject),
    rule(In, None, None, udp(Some(Port(111)), None), St::NewRelEst, Ex::None, Reject),
    rule(In, None, None, tcp(Some(Port(2049)), None, None), St::NewRelEst, Ex::None, Reject),
    rule(In, None, None, udp(Some(Port(2049)), None), St::NewRelEst, Ex::None, Reject),
    rule(In, None, None, tcp(None, Some(Port(3490)), None), St::NewEst, Ex::None, Reject),
    // Firewall liveness probe port (silent drop) and loopback.
    rule(In, None, None, tcp(None, Some(Port(7374)), None), St::Any, Ex::None, Drop),
    rule(In, Some(Lo), None, Protocol::Any, St::Any, Ex::None, Accept),
    // Invalid packets, malformed TCP flag combinations and non-SYN new connections.
    rule(In, None, None, Protocol::Any, St::Invalid, Ex::None, Drop),
    bogus_tcp("FIN,SYN", "FIN,SYN"),
    bogus_tcp("SYN,RST", "SYN,RST"),
    bogus_tcp("FIN,SYN,PSH", "FIN,SYN,PSH"),
    bogus_tcp("FIN,SYN,RST", "FIN,SYN,RST"),
    bogus_tcp("FIN,SYN,RST,PSH", "FIN,SYN,RST,PSH"),
    bogus_tcp("FIN,SYN,RST,PSH,ACK,URG", "NONE"),
    bogus_tcp("FIN,SYN,RST,PSH,ACK,URG", "FIN,SYN,RST,PSH,ACK,URG"),
    bogus_tcp("FIN,SYN,RST,PSH,ACK,URG", "FIN,PSH,URG"),
    bogus_tcp("FIN,SYN,RST,PSH,ACK,URG", "FIN,SYN,RST,ACK,URG"),
    rule(In, None, None, tcp(None, None, Some(NOT_SYN)), St::New, Ex::None, Drop),
    // SYN jump to the empty `syn_flood` chain (matching the unit's live state).
    rule(In, None, None, tcp(None, None, Some(SYN_ONLY)), St::Any, Ex::None, SynFlood),
    // Rate-limited inbound HTTP.
    rule(
        In,
        None,
        None,
        tcp(None, Some(Port(80)), None),
        St::Any,
        Ex::Limit { rate: "25/min", burst: 100 },
        Accept,
    ),
    // DNS replies and outgoing HTTP/HTTPS replies.
    rule(In, None, None, udp(Some(Port(53)), Some(EPHEMERAL)), St::Any, Ex::None, Accept),
    rule(In, None, None, tcp(Some(Port(80)), None, None), St::Established, Ex::None, Accept),
    rule(In, None, None, tcp(Some(Port(443)), None, None), St::Established, Ex::None, Accept),
    // USB network / MirrorLink / SSDP / USB DHCP.
    rule(In, Some(Usb), None, udp(Some(Port(1900)), None), St::Any, Ex::None, Accept),
    rule(In, Some(Usb), Some(SSDP_MULTICAST), Protocol::Any, St::Any, Ex::None, Accept),
    rule(In, Some(Usb), None, tcp(None, None, None), St::Established, Ex::None, Accept),
    rule(In, Some(Usb), None, udp(Some(Port(67)), Some(Port(68))), St::Any, Ex::None, Accept),
    rule(In, Some(Usb), None, udp(None, Some(MSEARCH)), St::Any, Ex::None, Accept),
    // ICMP echo replies.
    rule(In, None, None, Protocol::Icmp { icmp_type: 0 }, St::RelEst, Ex::None, Accept),
    // General DNS (UDP and TCP 53).
    rule(In, None, None, udp(Some(Port(53)), None), St::Any, Ex::None, Accept),
    rule(In, None, None, udp(None, Some(Port(53))), St::Any, Ex::None, Accept),
    rule(In, None, None, udp(Some(Port(53)), Some(EPHEMERAL)), St::Established, Ex::None, Accept),
    rule(
        In,
        None,
        None,
        tcp(Some(Port(53)), Some(EPHEMERAL), None),
        St::Established,
        Ex::None,
        Accept,
    ),
    // Inbound HTTP/HTTPS from ephemeral ports and HTTPS on eth0.
    rule(In, None, None, tcp(Some(EPHEMERAL), Some(Port(443)), None), St::Any, Ex::None, Accept),
    rule(In, None, None, tcp(Some(EPHEMERAL), Some(Port(80)), None), St::Any, Ex::None, Accept),
    rule(In, Some(Eth0), None, tcp(None, Some(Port(443)), None), St::NewEst, Ex::None, Accept),
    // General DHCP.
    rule(In, None, None, udp(None, Some(DHCP)), St::Any, Ex::None, Accept),
    rule(In, None, None, udp(Some(DHCP), None), St::Any, Ex::None, Accept),
    // Rejected audio-tuning ports on eth0.
    rule(In, Some(Eth0), None, tcp(None, Some(Port(4000)), None), St::NewEst, Ex::None, Reject),
    rule(In, Some(Eth0), None, tcp(None, Some(Port(4100)), None), St::NewEst, Ex::None, Reject),
    // ATB MQTT over USB (both EU and alternate ATB addresses) and Webportal MQTTS replies.
    rule(
        In,
        Some(Usb),
        Some(ATB_EU_ADDRESS),
        tcp(None, Some(Port(1883)), None),
        St::NewEst,
        Ex::None,
        Accept,
    ),
    rule(
        In,
        Some(Usb),
        Some(ATB_ALT_ADDRESS),
        tcp(None, Some(Port(1883)), None),
        St::NewEst,
        Ex::None,
        Accept,
    ),
    rule(In, None, None, tcp(Some(Port(8883)), None, None), St::Established, Ex::None, Accept),
    // --- FORWARD ---
    rule(Fwd, None, None, Protocol::Any, St::Invalid, Ex::None, Drop),
    rule(Fwd, None, None, udp(None, Some(DHCP)), St::Any, Ex::None, Accept),
    // --- OUTPUT ---
    // Rooted SSH server traffic (any state, matching the rooted car's live rule).
    rule(Out, None, None, tcp(Some(Port(22)), None, None), St::Any, Ex::None, Accept),
    // Outbound USB SYN connection cap and ConnMan DNS probe block (must precede outbound allows).
    rule(Out, Some(Usb), None, tcp(None, None, Some(SYN_ONLY)), St::Any, Ex::ConnLimit(10), Reject),
    rule(
        Out,
        None,
        None,
        udp(None, Some(Port(53))),
        St::Any,
        Ex::DnsHex(CONNMAN_PROBE_DNS_HEX),
        Reject,
    ),
    // Disabled tool ports: RPC (111), NFS (2049) and DLT (3490, before loopback as on unit).
    rule(Out, None, None, tcp(None, Some(Port(111)), None), St::NewEst, Ex::None, Reject),
    rule(Out, None, None, udp(None, Some(Port(111))), St::NewEst, Ex::None, Reject),
    rule(Out, None, None, tcp(None, Some(Port(2049)), None), St::NewEst, Ex::None, Reject),
    rule(Out, None, None, udp(None, Some(Port(2049))), St::NewEst, Ex::None, Reject),
    rule(Out, None, None, tcp(Some(Port(3490)), None, None), St::NewEst, Ex::None, Reject),
    // Firewall liveness probe port (silent drop), loopback and invalid drop.
    rule(Out, None, None, tcp(Some(Port(7374)), None, None), St::Any, Ex::None, Drop),
    rule(Out, Some(Lo), None, Protocol::Any, St::Any, Ex::None, Accept),
    rule(Out, None, None, Protocol::Any, St::Invalid, Ex::None, Drop),
    // DNS UDP queries and outgoing HTTP/HTTPS.
    rule(Out, None, None, udp(Some(EPHEMERAL), Some(Port(53))), St::Any, Ex::None, Accept),
    rule(Out, None, None, tcp(None, Some(Port(80)), None), St::NewEst, Ex::None, Accept),
    rule(Out, None, None, tcp(None, Some(Port(443)), None), St::NewEst, Ex::None, Accept),
    // USB network / MirrorLink / SSDP / USB DHCP / MQTT replies.
    rule(Out, Some(Usb), None, udp(None, Some(Port(1900))), St::Any, Ex::None, Accept),
    rule(
        Out,
        Some(Usb),
        None,
        tcp(None, None, Some(SYN_ONLY)),
        St::Any,
        Ex::Owner("stdOVIPuser"),
        Accept,
    ),
    rule(Out, Some(Usb), None, tcp(None, None, None), St::Established, Ex::None, Accept),
    rule(Out, Some(Usb), None, udp(None, Some(EPHEMERAL)), St::Any, Ex::None, Accept),
    rule(Out, Some(Usb), None, udp(Some(Port(68)), Some(Port(67))), St::Any, Ex::None, Accept),
    // ICMP echo requests.
    rule(Out, None, None, Protocol::Icmp { icmp_type: 8 }, St::NewRelEst, Ex::None, Accept),
    // General DNS (UDP and TCP 53).
    rule(Out, None, None, udp(Some(Port(53)), None), St::Any, Ex::None, Accept),
    rule(Out, None, None, udp(None, Some(Port(53))), St::Any, Ex::None, Accept),
    rule(Out, None, None, udp(Some(EPHEMERAL), Some(Port(53))), St::NewEst, Ex::None, Accept),
    rule(Out, None, None, tcp(Some(EPHEMERAL), Some(Port(53)), None), St::NewEst, Ex::None, Accept),
    // General HTTP/HTTPS and eth0 HTTPS replies.
    rule(Out, None, None, tcp(None, Some(Port(80)), None), St::Any, Ex::None, Accept),
    rule(Out, None, None, tcp(None, Some(Port(443)), None), St::Any, Ex::None, Accept),
    rule(
        Out,
        Some(Eth0),
        None,
        tcp(Some(Port(443)), None, None),
        St::Established,
        Ex::None,
        Accept,
    ),
    // General DHCP.
    rule(Out, None, None, udp(Some(DHCP), None), St::Any, Ex::None, Accept),
    rule(Out, None, None, udp(None, Some(DHCP)), St::Any, Ex::None, Accept),
    // Rejected audio-tuning ports on eth0 and outbound Webportal MQTTS.
    rule(
        Out,
        Some(Eth0),
        None,
        tcp(Some(Port(4000)), None, None),
        St::Established,
        Ex::None,
        Reject,
    ),
    rule(
        Out,
        Some(Eth0),
        None,
        tcp(Some(Port(4100)), None, None),
        St::Established,
        Ex::None,
        Reject,
    ),
    rule(Out, None, None, tcp(None, Some(Port(8883)), None), St::NewEst, Ex::None, Accept),
];

impl Rule {
    fn write_to(&self, out: &mut String) {
        let _ = write!(out, "-A {}", self.chain.name());
        if let Some(dest) = self.dest {
            let _ = write!(out, " -d {dest}/32");
        }
        if let Some(iface) = self.iface {
            let _ = write!(out, " {} {}", self.chain.iface_flag(), iface.name());
        }
        match self.proto {
            Protocol::Any => {}
            Protocol::Tcp { sport, dport, flags } => {
                out.push_str(" -p tcp");
                if sport.is_some() || dport.is_some() || flags.is_some() {
                    out.push_str(" -m tcp");
                }
                if let Some(sport) = sport {
                    let _ = write!(out, " --sport {sport}");
                }
                if let Some(dport) = dport {
                    let _ = write!(out, " --dport {dport}");
                }
                if let Some(flags) = flags {
                    if flags.negated {
                        out.push_str(" !");
                    }
                    let _ = write!(out, " --tcp-flags {} {}", flags.mask, flags.comp);
                }
            }
            Protocol::Udp { sport, dport } => {
                out.push_str(" -p udp");
                if sport.is_some() || dport.is_some() {
                    out.push_str(" -m udp");
                }
                if let Some(sport) = sport {
                    let _ = write!(out, " --sport {sport}");
                }
                if let Some(dport) = dport {
                    let _ = write!(out, " --dport {dport}");
                }
            }
            Protocol::Icmp { icmp_type } => {
                let _ = write!(out, " -p icmp -m icmp --icmp-type {icmp_type}");
            }
        }
        if let Some(states) = self.states.as_str() {
            let _ = write!(out, " -m state --state {states}");
        }
        match self.extra {
            Ex::None => {}
            Ex::Limit { rate, burst } => {
                let _ = write!(out, " -m limit --limit {rate} --limit-burst {burst}");
            }
            Ex::ConnLimit(above) => {
                let _ = write!(
                    out,
                    " -m connlimit --connlimit-above {above} --connlimit-mask 32 --connlimit-saddr"
                );
            }
            Ex::Owner(user) => {
                let _ = write!(out, " -m owner --uid-owner {user}");
            }
            Ex::DnsHex(hex) => {
                let _ = write!(out, " -m string --hex-string \"{hex}\" --algo bm --to 65535");
            }
        }
        match self.target {
            Accept => out.push_str(" -j ACCEPT\n"),
            Drop => out.push_str(" -j DROP\n"),
            Reject => out.push_str(" -j REJECT --reject-with icmp-port-unreachable\n"),
            SynFlood => out.push_str(" -j syn_flood\n"),
        }
    }
}

/// Renders the static IPv4 rules in `iptables-restore` format.
fn ipv4_rules() -> String {
    let mut out = String::from(
        "# nac-emu: static IPv4 firewall modelling the rooted head unit's effective filter\n\
         *nat\n\
         :PREROUTING ACCEPT [0:0]\n\
         :INPUT ACCEPT [0:0]\n\
         :OUTPUT ACCEPT [0:0]\n\
         :POSTROUTING ACCEPT [0:0]\n\
         COMMIT\n\
         *filter\n\
         :INPUT DROP [0:0]\n\
         :FORWARD DROP [0:0]\n\
         :OUTPUT DROP [0:0]\n\
         :syn_flood - [0:0]\n",
    );
    for r in IPV4_FILTER_RULES {
        r.write_to(&mut out);
    }
    out.push_str("COMMIT\n");
    out
}

/// Renders the static IPv6 rules in `ip6tables-restore` format.
fn ipv6_rules() -> &'static str {
    "# nac-emu: static IPv6 firewall modelling the head unit's effective filter\n\
     *filter\n\
     :INPUT DROP [0:0]\n\
     :FORWARD DROP [0:0]\n\
     :OUTPUT DROP [0:0]\n\
     :syn_flood - [0:0]\n\
     COMMIT\n"
}

/// The `var/oip` subtree holding the static IPv4 and IPv6 rule files.
pub fn layout() -> Layout {
    Layout::new().file(format!("iptables/{RULES_FILE}"), ipv4_rules(), Attr::root(0o644)).file(
        format!("ip6tables/{RULES_FILE}"),
        ipv6_rules(),
        Attr::root(0o644),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Accounts;
    use crate::materialize::{Change, Found, tests::Fake};

    fn rule_lines(rendered: &str) -> Vec<&str> {
        rendered.lines().filter(|line| !line.starts_with('#') && !line.is_empty()).collect()
    }

    fn position(lines: &[&str], needle: &str) -> usize {
        lines
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("missing rule matching {needle:?}"))
    }

    #[test]
    fn ipv4_filter_has_drop_policies_empty_syn_flood_and_no_mangle_or_exploit_port() {
        let rendered = ipv4_rules();
        assert!(!rendered.contains("31337"), "exploit port 31337 must never be present");
        assert!(!rendered.contains("*mangle"), "mangle belongs to ConnMan at runtime");
        let lines = rule_lines(&rendered);
        assert!(lines.contains(&"*nat"));
        assert!(lines.contains(&"*filter"));
        assert!(lines.contains(&":INPUT DROP [0:0]"));
        assert!(lines.contains(&":FORWARD DROP [0:0]"));
        assert!(lines.contains(&":OUTPUT DROP [0:0]"));
        assert!(lines.contains(&":syn_flood - [0:0]"));
        assert!(!lines.iter().any(|line| line.starts_with("-A syn_flood")));
        assert_eq!(lines.iter().filter(|&&line| line == "COMMIT").count(), 2);
    }

    #[test]
    fn rooted_ssh_is_accepted_without_rejection() {
        let rendered = ipv4_rules();
        let lines = rule_lines(&rendered);
        assert!(lines.contains(&"-A INPUT -p tcp -m tcp --dport 22 -j ACCEPT"));
        assert!(lines.contains(&"-A OUTPUT -p tcp -m tcp --sport 22 -j ACCEPT"));
        assert!(!lines.iter().any(|line| line.contains("--dport 22") && line.contains("REJECT")));
        assert!(!lines.iter().any(|line| line.contains("--sport 22") && line.contains("REJECT")));
    }

    #[test]
    fn mqtt_accepts_both_atb_addresses_over_usb_only() {
        let rendered = ipv4_rules();
        let lines = rule_lines(&rendered);
        for addr in [ATB_EU_ADDRESS, ATB_ALT_ADDRESS] {
            let expected = format!(
                "-A INPUT -d {addr}/32 -i usb+ -p tcp -m tcp --dport 1883 -m state --state NEW,ESTABLISHED -j ACCEPT"
            );
            assert!(lines.contains(&expected.as_str()), "missing {expected}");
        }
        assert!(lines.contains(&"-A OUTPUT -o usb+ -p tcp -m state --state ESTABLISHED -j ACCEPT"));
    }

    #[test]
    fn critical_rule_ordering_matches_the_unit() {
        let rendered = ipv4_rules();
        let lines = rule_lines(&rendered);
        assert!(
            position(&lines, "-A INPUT -p tcp -m tcp --dport 3490")
                < position(&lines, "-A INPUT -i lo -j ACCEPT")
        );
        assert!(
            position(&lines, "-A OUTPUT -p tcp -m tcp --sport 3490")
                < position(&lines, "-A OUTPUT -o lo -j ACCEPT")
        );
        assert!(
            position(&lines, "-m connlimit --connlimit-above 10")
                < position(
                    &lines,
                    "-A OUTPUT -o usb+ -p tcp -m tcp --tcp-flags FIN,SYN,RST,ACK SYN -m owner"
                )
        );
        assert!(
            position(&lines, CONNMAN_PROBE_DNS_HEX)
                < position(
                    &lines,
                    "-A OUTPUT -p udp -m udp --sport 1024:65535 --dport 53 -j ACCEPT"
                )
        );
        assert!(
            position(&lines, "--dport 80 -m limit --limit 25/min --limit-burst 100 -j ACCEPT")
                < position(
                    &lines,
                    "-A INPUT -p tcp -m tcp --sport 1024:65535 --dport 80 -j ACCEPT"
                )
        );
    }

    #[test]
    fn ipv6_filter_drops_everything_with_empty_syn_flood() {
        let rendered = ipv6_rules();
        assert!(!rendered.contains("31337"));
        assert_eq!(
            rule_lines(rendered),
            [
                "*filter",
                ":INPUT DROP [0:0]",
                ":FORWARD DROP [0:0]",
                ":OUTPUT DROP [0:0]",
                ":syn_flood - [0:0]",
                "COMMIT",
            ]
        );
    }

    #[test]
    fn ipv4_filter_covers_all_car_allowances_and_rejections() {
        let rendered = ipv4_rules();
        let lines = rule_lines(&rendered);
        let required = [
            "-A INPUT -p tcp -m tcp --sport 111 -m state --state NEW,RELATED,ESTABLISHED -j REJECT --reject-with icmp-port-unreachable",
            "-A INPUT -p udp -m udp --sport 2049 -m state --state NEW,RELATED,ESTABLISHED -j REJECT --reject-with icmp-port-unreachable",
            "-A INPUT -p tcp -m tcp --dport 7374 -j DROP",
            "-A INPUT -p tcp -m tcp ! --tcp-flags FIN,SYN,RST,ACK SYN -m state --state NEW -j DROP",
            "-A INPUT -p tcp -m tcp --tcp-flags FIN,SYN,RST,ACK SYN -j syn_flood",
            "-A INPUT -d 239.255.255.250/32 -i usb+ -j ACCEPT",
            "-A INPUT -i usb+ -p udp -m udp --dport 1901:1906 -j ACCEPT",
            "-A INPUT -p icmp -m icmp --icmp-type 0 -m state --state RELATED,ESTABLISHED -j ACCEPT",
            "-A INPUT -i eth0 -p tcp -m tcp --dport 4000 -m state --state NEW,ESTABLISHED -j REJECT --reject-with icmp-port-unreachable",
            "-A INPUT -i eth0 -p tcp -m tcp --dport 4100 -m state --state NEW,ESTABLISHED -j REJECT --reject-with icmp-port-unreachable",
            "-A INPUT -p tcp -m tcp --sport 8883 -m state --state ESTABLISHED -j ACCEPT",
            "-A FORWARD -m state --state INVALID -j DROP",
            "-A FORWARD -p udp -m udp --dport 67:68 -j ACCEPT",
            "-A OUTPUT -p tcp -m tcp --sport 7374 -j DROP",
            "-A OUTPUT -o usb+ -p tcp -m tcp --tcp-flags FIN,SYN,RST,ACK SYN -m owner --uid-owner stdOVIPuser -j ACCEPT",
            "-A OUTPUT -p icmp -m icmp --icmp-type 8 -m state --state NEW,RELATED,ESTABLISHED -j ACCEPT",
            "-A OUTPUT -p tcp -m tcp --dport 8883 -m state --state NEW,ESTABLISHED -j ACCEPT",
        ];
        for expected in required {
            assert!(lines.contains(&expected), "missing rule: {expected}");
        }
    }

    #[test]
    fn rw_data_materialize_upgrades_legacy_placeholder_without_touching_user_rules() {
        let accounts = Accounts::parse("root::0:0::/:/bin/sh\n", "root:x:0:\n");
        let legacy_open = b"*filter\n:INPUT ACCEPT [0:0]\nCOMMIT\n".to_vec();
        let user_rule = b"# user override\n".to_vec();
        let mut tree = Fake::default()
            .with("", Found::Dir, 0o755)
            .with("var", Found::Dir, 0o755)
            .with("var/oip", Found::Dir, 0o755)
            .with("var/oip/iptables", Found::Dir, 0o755)
            .with("var/oip/iptables/nac-emu.rules", Found::File(legacy_open), 0o644)
            .with("var/oip/iptables/50-user.rules", Found::File(user_rule.clone()), 0o644);

        let first = crate::Partition::RW_DATA.materialize(&accounts, &mut tree).unwrap();
        assert_eq!(first.count(Change::Replaced), 1);
        assert_eq!(tree.get("var/oip/iptables/50-user.rules").found, Found::File(user_rule));
        assert_eq!(
            tree.get("var/oip/iptables/nac-emu.rules").found,
            Found::File(ipv4_rules().into_bytes())
        );
        assert_eq!(
            tree.get("var/oip/ip6tables/nac-emu.rules").found,
            Found::File(ipv6_rules().as_bytes().to_vec())
        );

        // No modified path is reported twice across initial + enforced materialization, and a
        // second boot makes zero writes.
        let mut seen = std::collections::HashSet::new();
        for (path, _) in first.modified() {
            assert!(seen.insert(path), "duplicate modified entry for {}", path.display());
        }
        let second = crate::Partition::RW_DATA.materialize(&accounts, &mut tree).unwrap();
        assert_eq!(second.modified().count(), 0);
    }
}
