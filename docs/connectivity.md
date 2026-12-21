# Connectivity: telematics box, Wi-Fi and online services

## The head unit has no modem

There is no cellular stack on the head unit (no oFono, QMI, MBIM or PPP setup); its network
drivers are USB Ethernet classes (`cdc_ether`, `cdc_ncm`, `rndis_host`, `ipheth`, …) and the
SoC's Ethernet. Connectivity comes from outside:

| Gateway | Technology type in ConnectionManager |
|---|---|
| Telematics box (ATB/BTA, own SIM) over USB | `CONN_MGR_GATEWAY_TECH_TYPE_ATB` |
| Phone via Wi-Fi hotspot | `CONN_MGR_GATEWAY_TECH_TYPE_WIFI` |
| Phone via USB tethering | `CONN_MGR_GATEWAY_TECH_TYPE_USB` |
| Phone via Bluetooth PAN | `CONN_MGR_GATEWAY_TECH_TYPE_BLUETOOTH` |

When the telematics box is present, ConnectionManager always moves it to the top of the gateway
list.

## Telematics box (ATB)

The ATB is PSA's telematics unit with its own SIM: it places the emergency (eCall) and
assistance calls its roof buttons ask for, and is the head unit's mobile data connection. It
attaches to the head unit as a **USB network device** (manufacturer `SIERRA WIRELESS`, product
string `PSA PEUGEOT CITROEN`, product id `0201` for the ATB2 EU; the vendor id isn't checked), the
head unit `192.168.193.2` and the box `192.168.193.1`, its gateway, and the two talk **MQTT** over
that link, the box connecting to the head unit's broker (`atb/location`, `atb/telco/status`,
`atb/state`, `atb/hmi_req` from the box; `btel/telco/con_req`, `btel/hmi_ack` from the head unit).

The box's identity, link, topics and pop-ups, and the emulated box, are in [atb.md](atb.md).

## Wi-Fi

The Wi-Fi of the CSR9300 Bluetooth and Wi-Fi chip ([bluetooth-wifi-chip.md](bluetooth-wifi-chip.md))
is managed by `wifimgr`:

- **Access point:** `hostapd` on 2.4 GHz with WPS for up to 8 clients, `dnsmasq` leases in
  `172.31.254.0/27`, and NAT to whichever gateway is active, so passengers share the car's uplink.
- **Client mode:** connman with `wpa_supplicant` (WEXT). A joined network becomes a gateway
  option, with a data-usage disclaimer per gateway. In the emulator, enabling the single virtual
  Wi-Fi network in the `nactwin` sidebar exposes an Open or WPA2-PSK 2.4 GHz access point on
  `unifi0` backed by a loopback-only QEMU slirp network (`192.168.194.0/24`, gateway
  `192.168.194.1`, DHCP start `192.168.194.2`, DNS `192.168.194.3`), disjoint from both the ATB
  (`192.168.193.0/24`) and the `unifi1` hotspot (`172.31.254.0/24`).

## Online services

Connected services (traffic, weather, parking, POI) go through `TsmMiddleware`. It authenticates
with the unit's device certificate and trusts only the PSA root; service URLs come from
persistence. It distinguishes `TSM_GW_INTERNAL` (the ATB) from `TSM_GW_EXTERNAL` (a phone link),
so the services are designed to work over a phone connection too.

## TLS trust

The root filesystem ships no public CA bundle: the default paths of libcurl, OpenSSL, Qt and
TomTom's libraries point to files that don't exist, so connections to arbitrary public servers
fail. The trust anchors in use:

- the PSA root, on the EFS partition (connected services, updates, licences, secure time);
- TomTom's package-signing certificates, including a development key (`package-dev-pub.pem`);
- Google's Android Auto root;
- the MirrorLink root.
