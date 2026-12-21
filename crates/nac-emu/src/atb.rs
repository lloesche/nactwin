//! The telematics box in the machine: where QEMU and the box ([`nac_atb`]) meet.
//!
//! The box is a host-side program; QEMU gives it three links, each a TCP port on the loopback
//! interface that QEMU serves ([`AtbPorts`]):
//!
//! - a `usb-redir` device on the [USB controller](crate::usb), through which the box is a USB
//!   device of the emulated unit;
//! - a `stream` netdev joined by a hub to a user-mode network (slirp) set up as the box's side
//!   of the link: the box's address as the gateway, DHCP handing out the head unit's address,
//!   DNS, and the host's internet as the box's mobile network;
//! - a port that network forwards to the head unit's MQTT broker (so the box's connection
//!   arrives from the box's address, as in the car), plus an optional forward to the rooted
//!   unit's SSH server (added either at startup or at runtime over QMP).

use std::fmt::Write as _;
use std::fs::File;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};

use nac_atb::network::{
    BOX_ADDRESS, BROKER_PORT, DNS_ADDRESS, HEAD_UNIT_ADDRESS, PREFIX, SSH_PORT, SUBNET,
};
use nac_atb::{Fix, Identity, Links, TelematicsBox};

use crate::usb;

/// QEMU netdev id for the telematics box's user-mode (slirp) network, also used by QMP
/// `hostfwd_add` / `hostfwd_remove` for runtime SSH forwarding.
pub const NETDEV_ID: &str = "atb-net";

/// The ports of the box's links, free ones picked at every start: only the box uses them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AtbPorts {
    pub usb: u16,
    pub network: u16,
    pub mqtt: u16,
}

impl AtbPorts {
    pub fn free() -> io::Result<Self> {
        // Held together until all are picked, so they differ.
        let listeners = [(); 3].map(|()| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)));
        let [usb, network, mqtt] = listeners;
        Ok(Self {
            usb: usb?.local_addr()?.port(),
            network: network?.local_addr()?.port(),
            mqtt: mqtt?.local_addr()?.port(),
        })
    }

    fn links(self) -> Links {
        let local = |port| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        Links { usb: local(self.usb), network: local(self.network), mqtt: local(self.mqtt) }
    }
}

/// The QEMU arguments giving the box its links, optionally forwarding `ssh` to the unit's SSH
/// port from startup.
pub(crate) fn qemu_args(ports: AtbPorts, ssh: Option<SocketAddr>) -> Vec<String> {
    let bus = usb::BUS;
    let port = usb::ATB_PORT;
    let mut user = format!(
        "user,id={NETDEV_ID},ipv6=off,net={SUBNET}/{PREFIX},host={BOX_ADDRESS},\
         dhcpstart={HEAD_UNIT_ADDRESS},dns={DNS_ADDRESS},\
         hostfwd=tcp:127.0.0.1:{}-{HEAD_UNIT_ADDRESS}:{BROKER_PORT}",
        ports.mqtt
    );
    if let Some(ssh) = ssh {
        let _ = write!(user, ",hostfwd=tcp:{ssh}-{HEAD_UNIT_ADDRESS}:{SSH_PORT}");
    }
    [
        "-chardev",
        &format!("socket,id=atb-usb,host=127.0.0.1,port={},server=on,wait=off", ports.usb),
        "-device",
        &format!("usb-redir,chardev=atb-usb,bus={bus},port={port},id=atb"),
        "-netdev",
        &user,
        "-netdev",
        &format!(
            "stream,id=atb-link,server=on,addr.type=inet,addr.host=127.0.0.1,addr.port={}",
            ports.network
        ),
        "-netdev",
        &format!("hubport,id=atb-hub-net,hubid=0,netdev={NETDEV_ID}"),
        "-netdev",
        "hubport,id=atb-hub-link,hubid=0,netdev=atb-link",
    ]
    .map(str::to_owned)
    .into()
}

/// Starts the box (an ATB2 EU, the kind the head unit expects in a European car) on QEMU's
/// links, reporting `fix` on `atb/location` and logging to `log`. QEMU must be up (see
/// [`TelematicsBox::start`]).
pub(crate) fn start(ports: AtbPorts, fix: Fix, log: File) -> io::Result<TelematicsBox> {
    TelematicsBox::start(ports.links(), Identity::atb2_eu(), fix, Some(log))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORTS: AtbPorts = AtbPorts { usb: 4601, network: 4602, mqtt: 4603 };
    const SSH_LOCAL: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4604));
    const SSH_LAN: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 4604));

    fn values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2).filter(|w| w[0] == flag).map(|w| w[1].as_str()).collect()
    }

    #[test]
    fn the_box_is_a_redirected_usb_device_on_the_controller() {
        let args = qemu_args(PORTS, None);
        assert_eq!(values(&args, "-device"), ["usb-redir,chardev=atb-usb,bus=usb.0,port=1,id=atb"]);
        assert_eq!(
            values(&args, "-chardev"),
            ["socket,id=atb-usb,host=127.0.0.1,port=4601,server=on,wait=off"]
        );
    }

    #[test]
    fn its_network_hands_out_the_head_units_address_and_forwards_ssh_only_when_asked() {
        let args = qemu_args(PORTS, None);
        let netdevs = values(&args, "-netdev");
        let user = netdevs.iter().find(|n| n.starts_with("user,")).unwrap();
        let expected = [
            format!("id={NETDEV_ID}"),
            format!("net={SUBNET}/{PREFIX}"),
            format!("host={BOX_ADDRESS}"),
            format!("dhcpstart={HEAD_UNIT_ADDRESS}"),
            format!("dns={DNS_ADDRESS}"),
            format!("hostfwd=tcp:127.0.0.1:4603-{HEAD_UNIT_ADDRESS}:{BROKER_PORT}"),
        ];
        for option in &expected {
            assert!(user.contains(option), "{user} lacks {option}");
        }
        assert!(
            !user.contains(&format!("-{HEAD_UNIT_ADDRESS}:{SSH_PORT}")),
            "SSH forward must be absent by default: {user}"
        );
        // The stream and the user network share one hub.
        let hubbed: Vec<_> = netdevs
            .iter()
            .filter(|n| n.starts_with("hubport,"))
            .map(|n| n.rsplit_once("netdev=").unwrap().1)
            .collect();
        assert_eq!(hubbed, [NETDEV_ID, "atb-link"]);
        assert!(
            netdevs.iter().any(|n| n.starts_with("stream,id=atb-link,") && n.ends_with("=4602"))
        );

        let local_args = qemu_args(PORTS, Some(SSH_LOCAL));
        let local_user =
            values(&local_args, "-netdev").into_iter().find(|n| n.starts_with("user,")).unwrap();
        assert!(
            local_user
                .contains(&format!("hostfwd=tcp:127.0.0.1:4604-{HEAD_UNIT_ADDRESS}:{SSH_PORT}")),
            "{local_user}"
        );

        let lan_args = qemu_args(PORTS, Some(SSH_LAN));
        let lan_user =
            values(&lan_args, "-netdev").into_iter().find(|n| n.starts_with("user,")).unwrap();
        assert!(
            lan_user.contains(&format!("hostfwd=tcp:0.0.0.0:4604-{HEAD_UNIT_ADDRESS}:{SSH_PORT}")),
            "{lan_user}"
        );
    }

    #[test]
    fn free_ports_differ() {
        let ports = AtbPorts::free().unwrap();
        assert!(
            ports.usb != ports.network && ports.network != ports.mqtt && ports.usb != ports.mqtt
        );
    }
}
