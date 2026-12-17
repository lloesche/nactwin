#!/bin/bash
# ATB emulator: MQTT side. Talks to the NAC's own mosquitto broker over usb0.
#   usage: ./atb_mqtt.sh            (needs mosquitto-clients)
# Formats from TelematicBoxManagerSvc (NAC 21.08.90.52); see README.md.
set -uo pipefail

NAC=${NAC:-172.31.254.254}
PORT=${PORT:-1883}
INTERVAL=${INTERVAL:-3}          # seconds between status messages (verify)
STATE=${STATE:-1}                # NAC sets busy=(value==0); 1 should mean "available" (verify)
ACCESS=${ACCESS:-HSPA}           # GPRS EDGE UMTS HSPA HSPA_PLUS (string vs int: verify)
SPEED=${SPEED:-7200}
SIGNAL=${SIGNAL:-4}
LOG=${LOG:-atb-mqtt-$(date +%s).log}

telco() {
  printf '<registration>1</registration><data_chan_avail>1</data_chan_avail><access_type>%s</access_type><data_chan_speed>%s</data_chan_speed><signal_strength>%s</signal_strength>' \
    "$ACCESS" "$SPEED" "$SIGNAL"
}

echo "waiting for NAC broker at $NAC:$PORT ..."
until timeout 2 bash -c "</dev/tcp/$NAC/$PORT" 2>/dev/null; do sleep 2; done
echo "broker reachable"

# log everything the NAC sends to the ATB (and anything else on the broker)
mosquitto_sub -h "$NAC" -p "$PORT" -i atbemu-sub -t '#' -v | while read -r line; do
  echo "$(date +%T) RX $line" | tee -a "$LOG"
done &
SUB=$!
trap 'kill $SUB 2>/dev/null' EXIT

while true; do
  mosquitto_pub -h "$NAC" -p "$PORT" -i atbemu-pub -t atb/state -m "$STATE"
  mosquitto_pub -h "$NAC" -p "$PORT" -i atbemu-pub -t atb/telco/status -m "$(telco)"
  echo "$(date +%T) TX state=$STATE telco=$(telco)" >> "$LOG"
  sleep "$INTERVAL"
done
