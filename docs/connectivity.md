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

The ATB is PSA's telematics unit with its own SIM (eCall, connected services). It attaches to the
head unit as a **USB network gadget**:

- **Identity:** the USB product string `PSA PEUGEOT CITROEN` with product IDs `0201` (ATB2 EU),
  `0102` or `0103`, or `ATB2 Composite Gadget` with `ffff`. The vendor ID is not checked
  (`80-ATB-COND-START.rules`, `TelematicBoxManagerSvc`).
- **Network:** the head unit `172.31.254.254`, the ATB `172.31.254.253`, which is the default
  gateway.
- **Control:** MQTT. The head unit runs the broker (mosquitto 1.2.2, anonymous, port 1883) and
  the ATB connects to it. Topics:
  - from the ATB: `atb/state`, `atb/telco/status` (registration, data-channel availability,
    access type GPRS…HSPA+, speed, signal strength), `atb/btel_sms`, `atb/hmi_req`;
  - from the head unit: `btel/hmi_ack`, `btel/telco/con_req`.

A protocol description and a prototype emulator are in [`atb-emulator/`](../atb-emulator).

## Wi-Fi

The CSR UniFi chip (SDIO) is managed by `wifimgr`:

- **Access point:** `hostapd` on 2.4 GHz with WPS for up to 8 clients, `dnsmasq` leases in
  `172.31.254.0/27`, and NAT to whichever gateway is active, so passengers share the car's uplink.
- **Client mode:** connman with `wpa_supplicant`. A joined network becomes a gateway option, with
  a data-usage disclaimer per gateway.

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
