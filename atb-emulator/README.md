# ATB (telematics box) emulator

Goal: plug a device into the NAC's USB port that the head unit accepts as its
telematics box ("ATB"/"BTA"), so the NAC routes its online traffic through us.
Uses: watch/inspect connected-services traffic, give the NAC internet without a
PSA subscription, experiment with the ATB↔NAC protocol.

Everything below comes from static analysis of firmware 21.08.90.52 (see
[`docs/connectivity.md`](../docs/connectivity.md)). Items marked **(verify)** are inferred and need a check on the car.

## What the NAC expects

### 1. USB identity
| Check | Where | Value |
|---|---|---|
| udev start rule | `/usr/lib/udev/rules.d/80-ATB-COND-START.rules` | `SUBSYSTEM=="net"` on USB, `ATTRS{product}=="PSA PEUGEOT CITROEN"` + `idProduct` `0201` (ATB2 EU), `0102`, `0103`; or `"ATB2 Composite Gadget"` / `ffff` |
| TBM service | `TelematicBoxManagerSvc` `CUDevListenerThread::isDeviceATB` | iProduct + PID compared to persistence keys `ERG_OVIP_ATB2_EU_I_PRODUCT_VALUE` / `…_PRODUCT_ID_VALUE` (ATB3_EU, ATB2_CN variants too) |
| Vendor ID | nowhere | **not checked** |

The device must expose a **USB network function**. Host drivers available:
`cdc_ether` (ECM), `cdc_ncm`, `rndis_host`. Which one the real ATB uses is
unknown **(verify)**. Start with ECM.

### 2. IP link
- Interface is `usb0` on the NAC (connmand manages it; excluded devices are only
  `usb_eth0,eth0,eth1,eth_trace,unifi1,conti_pan`).
- CN variant (`/usr/sbin/atb_up.sh`): NAC `172.31.254.254/24`, ATB/gateway
  `172.31.254.253`, static. ConnectionManager also has the fallback
  `route add default gw 172.31.254.253 usb0`.
- EU variant: connman (so most likely **DHCP from the ATB**) **(verify)**.
  We serve DHCP that hands out exactly the CN addressing, which covers both.
- DNS: from DHCP on EU; CN hard-codes carrier DNS `10.172.42.1/2`, `10.178.4.3/4`.
- ConnectionManager makes the ATB's connman ethernet service the default
  gateway when the ATB is present ("ATB is Present, so set ATB priority to top"),
  matching the service by the MAC of the ATB USB net interface (looked up via
  the USB device manager over D-Bus, so it follows the USB identity).

### 3. MQTT control channel
- Broker = **mosquitto 1.2.2 on the NAC**, started with no config file ⇒ listens
  on `0.0.0.0:1883`, anonymous. `TelematicBoxManagerSvc` connects to `localhost`.
  The ATB therefore connects **in** to `172.31.254.254:1883`.
  Firewall: shipped dynamic rules accept TCP/UDP `1024:65535 → 1024:65535` on
  `usb+`; the static rules in `/var/oip/iptables` are generated at runtime
  **(verify 1883 is open on usb0)**.
- Only `TelematicBoxManagerSvc` uses MQTT on the NAC, so the broker carries ATB traffic only.

| Topic | Direction | Payload |
|---|---|---|
| `atb/state` | ATB → NAC | decimal ASCII (`strtol`). NAC stores `busy = (value == 0)` → `sgnBusyStatusChanged`. So send `1` for "available" **(verify polarity)** |
| `atb/telco/status` | ATB → NAC | flat XML-ish string, parsed by `QString::indexOf(tag)`/`mid`/`toInt`: `<registration>N</registration><data_chan_avail>N</data_chan_avail><access_type>T</access_type><data_chan_speed>N</data_chan_speed><signal_strength>N</signal_strength>`. `access_type` names known to the code: `GPRS EDGE UMTS HSPA HSPA_PLUS` (string vs. number **(verify)**) |
| `atb/btel_sms` | ATB → NAC | raw bytes (hex-logged), SMS to show on the HMI. **Don't send.** |
| `atb/hmi_req` | ATB → NAC | raw bytes, HMI requests (pop-ups, e.g. eCall/assistance). **Don't send.** |
| `btel/hmi_ack` | NAC → ATB | ack for HMI requests |
| `btel/telco/con_req` | NAC → ATB | NAC asks the ATB to (dis)connect the data channel |

Liveness: the NAC starts a periodic timer on the first message and counts
messages ("4 Periodic Message received" ⇒ ATB considered present; misses ⇒
absent). Publish `atb/state` + `atb/telco/status` every few seconds
(interval **(verify)**; 2–5 s should be safe).

## Prototype: Linux USB-gadget board
Any Linux board with a USB device/OTG port (Raspberry Pi Zero 2 W, Pi 4 via
USB-C, etc.) and Wi-Fi for the uplink (phone hotspot).

- `atb_gadget.sh` (run as root): configfs ECM gadget with the ATB identity,
  `usb0 = 172.31.254.253/24`, dnsmasq DHCP/DNS (hands out .254), NAT to the uplink.
- `atb_mqtt.sh`: waits for the NAC broker, logs every `btel/#` message, and
  publishes `atb/state` and `atb/telco/status` periodically.
- Capture: `tcpdump -i usb0 -w nac.pcap` shows all NAC online traffic (DNS names,
  TLS SNI, any plaintext). Connected services use TLS with PSA client certs,
  so payloads stay encrypted (no MITM without the PSA root).

## Caveats
- If the car has a real ATB connected to the NAC, two ATBs will be present.
  ConnectionManager picks by MAC/priority; behaviour is undefined **(verify)**.
  eCall/assistance runs inside the real ATB's own modem and isn't affected by
  the NAC's gateway choice. Never publish `atb/hmi_req` / `atb/btel_sms`.
- Easiest way to settle every **(verify)**: after rooting (open-my-nac), run
  `mosquitto_sub -h localhost -t '#' -v` and `tcpdump -i usb0` on the NAC
  while the real ATB is connected, and copy its exact payloads.

## Later: ESP32-S3 port
Feasible: TinyUSB NCM/ECM device + lwIP DHCP server + IP NAPT to Wi-Fi STA +
esp-mqtt client. Do this once the payload format is confirmed with the Linux prototype.
