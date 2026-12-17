#!/bin/bash
# ATB emulator: USB gadget + network side. Run as root on a Linux board with a
# USB device controller (e.g. Raspberry Pi Zero 2 W with dtoverlay=dwc2).
#   usage: sudo ./atb_gadget.sh up|down [uplink_iface]
# Identity/addressing from NAC firmware 21.08.90.52 (see README.md).
set -euo pipefail

G=/sys/kernel/config/usb_gadget/atb
UPLINK=${2:-wlan0}
ATB_IP=172.31.254.253      # gateway address the NAC expects
NAC_IP=172.31.254.254      # address we hand to the NAC
PRODUCT="PSA PEUGEOT CITROEN"
PID=0x0201                 # ATB2 EU; alternatives seen in rules: 0x0102 0x0103
VID=0x1d6b                 # not checked by the NAC; Linux Foundation placeholder
FUNC=ecm                   # ecm | ncm | rndis  (real ATB's choice unknown)

up() {
  modprobe libcomposite
  mountpoint -q /sys/kernel/config || mount -t configfs none /sys/kernel/config
  mkdir -p $G && cd $G
  echo $VID > idVendor
  echo $PID > idProduct
  echo 0x0100 > bcdDevice
  echo 0x0200 > bcdUSB
  mkdir -p strings/0x409
  echo "$PRODUCT" > strings/0x409/product
  echo "PSA PEUGEOT CITROEN" > strings/0x409/manufacturer
  echo "ATBEMU0001" > strings/0x409/serialnumber
  mkdir -p configs/c.1/strings/0x409
  echo "ATB" > configs/c.1/strings/0x409/configuration
  echo 250 > configs/c.1/MaxPower
  mkdir -p functions/$FUNC.usb0
  # stable, locally administered MACs
  echo 02:50:53:41:00:01 > functions/$FUNC.usb0/dev_addr   # our side
  echo 02:50:53:41:00:02 > functions/$FUNC.usb0/host_addr  # NAC side
  ln -sf functions/$FUNC.usb0 configs/c.1/
  ls /sys/class/udc | head -1 > UDC

  ip addr flush dev usb0 || true
  ip addr add $ATB_IP/24 dev usb0
  ip link set usb0 up

  # DHCP + DNS for the NAC: one lease, us as gateway and resolver
  dnsmasq --interface=usb0 --bind-interfaces --except-interface=lo \
    --dhcp-range=$NAC_IP,$NAC_IP,255.255.255.0,12h \
    --dhcp-option=option:router,$ATB_IP --dhcp-option=option:dns-server,$ATB_IP \
    --log-queries --log-dhcp --log-facility=/var/log/atb-dnsmasq.log \
    --pid-file=/run/atb-dnsmasq.pid

  # NAT the NAC out through the uplink
  sysctl -q -w net.ipv4.ip_forward=1
  iptables -t nat -C POSTROUTING -s 172.31.254.0/24 -o "$UPLINK" -j MASQUERADE 2>/dev/null ||
    iptables -t nat -A POSTROUTING -s 172.31.254.0/24 -o "$UPLINK" -j MASQUERADE
  echo "ATB gadget up: $FUNC, PID $PID, usb0=$ATB_IP, NAC gets $NAC_IP, uplink $UPLINK"
  echo "capture: tcpdump -i usb0 -w nac-\$(date +%s).pcap"
}

down() {
  [ -f /run/atb-dnsmasq.pid ] && kill "$(cat /run/atb-dnsmasq.pid)" || true
  iptables -t nat -D POSTROUTING -s 172.31.254.0/24 -o "$UPLINK" -j MASQUERADE 2>/dev/null || true
  if [ -d $G ]; then
    cd $G
    echo "" > UDC || true
    rm -f configs/c.1/$FUNC.usb0
    rmdir configs/c.1/strings/0x409 configs/c.1 functions/$FUNC.usb0 strings/0x409 2>/dev/null || true
    cd .. && rmdir atb
  fi
  echo "ATB gadget down"
}

case "${1:-}" in up) up ;; down) down ;; *) echo "usage: $0 up|down [uplink_iface]"; exit 1 ;; esac
