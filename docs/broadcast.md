# Broadcast: what the radio receives where the car is

On the road the unit's two FM tuners ([dirana.md](dirana.md)) receive the transmitters around
the car: strong local stations, weaker ones from further away, several on one frequency where
their areas meet, each with its RDS (name, programme identification, alternative frequencies).
As the car drives, stations fade and others come in, and the radio follows its programme to
another frequency of the same network. The emulator recreates that from real transmitter data
and a propagation model, and plays the station the radio is on from its live stream.

## The parts

| Part | Where | What |
|---|---|---|
| transmitters | [`nac_broadcast::transmitter`](../crates/nac-broadcast/src/transmitter.rs), [`bundled`](../crates/nac-broadcast/src/bundled.rs), imported by [`import`](../crates/nac-broadcast/src/import.rs) from [`wikipedia`](../crates/nac-broadcast/src/wikipedia.rs) | the catalogue: frequency, site, antenna height, power, pattern, polarisation, RDS identity of each FM transmitter; bundled by default |
| reception | [`propagation`](../crates/nac-broadcast/src/propagation.rs), [`reception`](../crates/nac-broadcast/src/reception.rs) | each transmitter's field strength where the car is, and its level at the antenna |
| the tuners | [`nac_dirana::radio`](../crates/nac-dirana/src/radio.rs) | what a tuner makes of the levels at its frequency: the wanted station, interference, noise, its quality registers, stereo, RDS |
| the radio link | [`nac_dirana::link`](../crates/nac-dirana/src/link.rs) | the host tells the emulated chip what is on air; the chip tells the host what its tuners are on and how its DSP passes the first tuner's sound on |
| sound | [`nac_broadcast::audio`](../crates/nac-broadcast/src/audio/mod.rs), [`streams`](../crates/nac-broadcast/src/streams.rs) | the station's live stream, from the bundled stream table or looked up in a public directory, decoded, conditioned by the reception and the unit's volume, played on the PC |
| the service | [`nac_broadcast::host`](../crates/nac-broadcast/src/host.rs) | ties it together for a running machine: the radio link and the sound, for the car's place |
| the car's place | `nactwin`'s [`car`](../crates/nactwin/src/car.rs), the `nac-broadcast` tool | its one owner: tells the GNSS receiver ([`nac_gnss::host`](../crates/nac-gnss/src/host.rs)) and the radio's service the same place |

The `nactwin` app runs the car for every machine it starts ([Using it](#using-it)); for a
machine started otherwise, `nac-broadcast serve` does.

## Transmitter data

The catalogue comes from the **German Wikipedia's articles on transmitter sites** (the category
trees "Sendeanlage in Deutschland" and those of the neighbouring countries). Each article
describes its site in an infobox (coordinates, height of the structure) and lists its FM
transmitters in a table of a common form: frequency, programme, RDS programme service name
(PS) and programme identification (PI), effective radiated power, antenna pattern (omni or the
main directions) and polarisation. The importer walks the categories through the MediaWiki API
and reads those tables; about 2100 FM transmitters at some 1000 sites.

Why this source: it is the one that is both complete enough and usable. The Bundesnetzagentur's
transmitter data is available to a closed user group only; FMLIST, the most complete list, is
licensed commercially; Wikidata and OpenStreetMap rarely carry frequencies, powers or PI codes.
Wikipedia's text is licensed CC BY-SA 4.0. The repository ships the derived catalogue as its
own data file under CC BY-SA 4.0 in
`crates/nac-broadcast/data/transmitters/transmitters.tsv`, alongside the licence text
(`LICENSE`) and `ATTRIBUTION.md` listing every contributing German Wikipedia article and the
changes made (`make runtime` and `make dist` copy `LICENSE` and `ATTRIBUTION.md` into
`licenses/transmitters/`). Both `nactwin` and `nac-broadcast` embed and use this catalogue by
default; `nac-broadcast import` (or `make radio-data`) refreshes it.

Long and medium wave are left out: the articles' tables of them list services that have ended
(Germany's AM broadcasting closed down in the 2010s, the neighbours' long wave by the early
2020s), mostly without saying so. The models, the catalogue's format and the link carry AM all
the same, as the chip's tuners do: a catalogue from another source, or a hand-made line, puts AM
stations on air.

What the data doesn't say, the catalogue fills in plainly: the antenna height is nine tenths of
the structure's (100 m where the article gives none), the programme type is unknown (0), a
transmitter without a PI in the article sends no RDS. A programme's alternative frequencies are
those of the other transmitters within 120 km of it, nearest first, matching exact PI or
sharing an IEC 62106 §3.2.1.1 supra-regional/regional network key (coverage nibble 3–15, same
country nibble, programme reference byte and programme name).

```sh
make radio-data   # refreshes the bundled transmitters.tsv, ATTRIBUTION.md and streams.tsv
# manual commands produce a local override file instead:
nac-broadcast import --catalogue data/broadcast/transmitters.tsv
nac-broadcast streams --catalogue data/broadcast/transmitters.tsv --output data/broadcast/streams.tsv
```

## Reception

**Field strength (FM).** Tabulated curves from ITU-R P.1546-6 (Figure 1, 100 MHz over land,
50 % of locations, 50 % of the time, 1 kW ERP) across eight effective antenna heights (10 to
1200 m) and distances from 1 to 1000 km, interpolated logarithmically in distance and height
(for 150 m: 73.6 dBµV/m at 10 km, 23.2 at 100 km, 4.8 at 200 km) and never above free space.
Transmitting heights outside 10–1200 m are clamped to the table's bounds; distances below 1 km
are extrapolated logarithmically from the 1–2 km segment down to 0.2 km (capped at free space),
and distances above 1000 km continue with the 500–1000 km slope. For a city-centre car's antenna
at 1.5 m above the road, ITU-R P.1546-6 Annex 5 §9 urban clutter (`R = 15 m`) gives 13.2 dB loss
against the 10 m reference (compared to 9.8 dB suburban `R = 10 m` and 12.9 dB rural/open).
Outside a directional antenna's main directions a transmitter radiates 10 dB less. Terrain and
buildings are not known: the model is their average. (AM, where a catalogue has it: the ground
wave over average land by Norton's approximation of the Sommerfeld attenuation; no sky wave.)

**At the antenna.** The model assumes an active FM aerial like the
[ATBB 4570.02](https://cdn-reichelt.de/documents/datenblatt/E910/ATBB_4570.02_db-de.pdf)
(0 dBi, 14 dB amplifier, 2.5 m of RG174). The cable loses about 0.7 dB near 100 MHz
([Fairview Microwave](https://www.fairviewmicrowave.com/content/dam/infinite-electronics/product-assets/fairview-microwave/olcc-datasheets/FMC0808174-0004.pdf#page=7)).
Subtract the [50 Ω antenna factor](https://interferencetechnology.com/wp-content/uploads/2024/03/IT-2024-EMC-Fundamentals-Guide.pdf#page=30)
of `20 log10(f in MHz) − 29.79` from the field strength in dBµV/m, then add the amplifier
gain less the cable loss. At 87.6 MHz this gives a tuner input in dBµV about 4.2 dB above
the field strength figure. On AM the model subtracts 10 dB. A horizontally polarised wave
loses another 3 dB on the vertical rod. Stations below 0 dBµV are left out.
Multipath (echoes off hills and buildings) is a stand-in: it grows with the distance and varies
from place to place, every 100 m or so.

**In the tuner** ([`nac_dirana::radio`](../crates/nac-dirana/src/radio.rs)). The strongest station
within 25 kHz of the tuned frequency is the wanted one; the others there interfere fully, and
neighbours one to four channels (100, 200, 300, 400 kHz) away are attenuated by 12, 38, 52 and
65 dB — the relative adjacent-channel rejection derived from ITU-R BS.412-9 Table 3 (stereophonic
steady interference, curve S1, ±75 kHz maximum deviation: 45 dB co-channel minus 33, 7, −7 and
−20 dB); a noise floor of 14.3 dBµV adds to them (thermal noise over a 120 kHz FM IF bandwidth
in 50 Ω plus ITU-R P.372-16 residential man-made noise at 100 MHz and the active aerial's 3.5 dB
amplifier noise figure, amplified by the same +13.3 dB net active aerial gain as incoming
signals). The level register reads all of it together; the signal-to-noise ratio (SNR) of the
wanted station decides the rest: no station below 3 dB, RDS from 10 dB (groups lost on the way to
22 dB), stereo from 20 dB, the ultrasonic-noise register falling as the SNR rises; the multipath
register is the station's multipath. When the stations on air change, the tuners keep their
frequency and receive anew; a station that keeps its PI keeps sending, with a new radio text
(its A/B flag turned) or AF list.

**RDS.** Programme service name (0A groups, their block C carrying the AF list by method A) and
radio text (2A), scheduled at standard broadcast proportions (11.4 groups/s total): 75 % 0A
(~8.6 groups/s, above IEC 62106 / EN 50067's nominal 4 groups/s PS rate) and 25 % 2A (~2.9
groups/s, close to IEC 62106's 0.2 full 64-character RadioText messages/s). Stations carrying
ALERT-C traffic use a 16-group cycle: 62.5 % 0A (~7.1 groups/s, above IEC 62106's 4 groups/s PS
rate), 12.5 % 2A (about half the IEC text rate to make room for traffic), 12.5 % 3A (alternating
the two ISO 14819-1 system variants every 8 groups / ~700 ms so a scanning tuner sees 3A within
its dwell window) and 12.5 % 8A (sent in consecutive pairs for message confirmation). The radio
text is the title the station's stream announces (its ICY metadata), as broadcasters' RDS encoders
send the title playing, else the programme's name.

At a parked car in Hamburg's centre about 250 transmitters reach the antenna above 0 dBµV, the
city's own (NDR 2, NDR 90,3, Radio Hamburg from Billwerder-Moorfleet) near 87 dBµV; in Frankfurt
the hr programmes from the Großer Feldberg near 65 dBµV.

### Simulated traffic

Stations marked `TMC` in the transmitter catalogue (those with RDS of NDR 1, NDR 2, NDR 90,3, NDR
Info, N-Joy and Deutschlandfunk, which the German Wikipedia's article
[Traffic Message Channel](https://de.wikipedia.org/wiki/Traffic_Message_Channel) lists as senders)
report simulated traffic ([`nac_broadcast::traffic`](../crates/nac-broadcast/src/traffic.rs)),
independent of real traffic and the live audio stream. The app's **Traffic** checkbox
(`road_traffic` in `settings.json`) switches between it and clear roads while the unit runs.

With traffic on, there are five reports at first, then three to eight most of the time; a new one
comes every two to eight minutes. A seeded random source draws the place, the kind and how long
it lasts:

| Kind | Event | Cancelled by | Share | Lasts |
|---|---|---|---|---|
| slow traffic | 115 | 128 | 40 % | 10–30 min |
| queuing traffic | 108 | 128 | 32 % | 10–40 min |
| stationary traffic | 101 | 128 | 10 % | 8–25 min |
| accident | 201 | 334 | 10 % | 25–60 min |
| roadworks | 701 | 801 | 6 % | 1–3 h |
| closed | 401 | 625 | 2 % | 30–90 min |

A report that is over is followed for three minutes by the "message cancelled" event of its update
class at the same location. Clearing the roads cancels all reports that way; after that those
stations send no 3A or 8A groups.

The unit removes its message of that update class at that location and in that direction. It renews
a message whenever it hears it again. The messages give no duration (code 0), so one it no longer
hears lasts 15 minutes, a closure or roadworks an hour. It stores up to 1000 messages and keeps
them over an orderly shutdown. So with traffic switched off the unit may show old reports for a
while, if it wasn't listening during the cancellation or was restarted; they expire by themselves.

RDS group 3A announces ALERT-C (application `CD46`, German table 1, regional scope, emulator
service ID 0). Each group cycle carries one message as two consecutive 8A groups, the next cycle
the next message, so more messages come round more slowly and the station name keeps its rate. The
separate TP flag identifies those stations as programmes with spoken traffic announcements.

The 18 places lie along a loop: Ring 2 from Altona to Moorfleet, the A 1 south to Harburg, the
A 7 north through the Elbtunnel to Othmarschen, and the Elbchaussee; three are in the other
direction. A message names the downstream end; its extent runs back against the direction of
travel, and the direction bit in block C is set for travel along the positive chain. The short
piece of the A 39 at Maschen has no location of its own.

The location codes and their chain come from the German TMC import in OpenStreetMap, for example
[Othmarschen](https://www.openstreetmap.org/node/496073)
(© [OpenStreetMap contributors](https://www.openstreetmap.org/copyright), ODbL).

## The radio link

A virtio serial port, `nac-radio`, carrying text lines
([`nac_dirana::link`](../crates/nac-dirana/src/link.rs) has the protocol). The host sends the
stations on air as a set (`air`, a `station` line each, `end`), when it connects and whenever the
car moves or a radio text changes; the guest daemon `nac-diranad` puts the set on air for both
tuners at once. The guest reports each tuner's frequency and SNR when they change, and the DSP's
primary channel (below). Without a host the chip receives its built-in test stations; a host that
goes away leaves the last set on air. The programme type can be followed by `TP`. The optional
station field after alternative frequencies carries traffic as `event location extent direction`
(decimal values followed by `+` or `-`), several messages separated by commas. The extended
station line requires a matching `nac-diranad`. Older guests reject lines containing the new
field.

## Sound

On the unit the first tuner's audio goes into the Dirana3's DSP, which mixes it to the
amplifier as the firmware set it; none of it passes through the i.MX or its sound cards. The
emulated DSP is a register model, so the host stands in for that path:

- **What plays.** The station the first tuner receives (the strongest within its capture range,
  as the chip hears it): its live stream. Between FM stations the tuner generates hiss locally.
  An unselected or switched-off tuner is silent.
- **The unit's say.** The audio driver sets the DSP's primary channel in its registers and
  memories; the chip keeps them as written and reports them over the radio link
  ([`nac_dirana::dsp`](../crates/nac-dirana/src/dsp.rs)): its source (audio register `20`, the
  input's ID that `CConnection::connectInput` writes; the first tuner is input 0), its mute
  (Y `f4409b`: `0000` muted, `07ff` open) and its main volume (Y `f44084` and `f44085`, two
  linear gain stages, `07ff` for 1). Both volume stages reset to zero, matching the DSP's
  silent power-on state, so the channel stays silent until the firmware writes both stages.
  During a seek the tuner mutes its own path (Y `f440e2`,
  same values) while the channel stays open. When the tuner feeds the channel, either mute
  silences it.
- **The amplifier.** On FM the product of the two gains is 0.0036 at the default volume (15)
  and 0.0630 at maximum (30). The host models the car's amplifier with a fixed gain of about
  24 dB so that maximum volume reaches full scale. At 15 the result is about 25 dB below
  full scale. The DSP registers and radio link carry the unamplified values.
- **The loudness.** Broadcasting rules limit how loud a station may be on air, but not on the web:
  the streams lie up to 10 dB apart, and the loud ones drown the unit's other sources at the
  same volume. The host therefore measures each stream as it plays (ITU-R BS.1770) and brings
  it to −16 LUFS, an emulator choice near the level of music streaming: how loud the real
  tuner's sound is at the DSP isn't known. A new station is close to its level within seconds,
  then the gain follows a running mean with a time constant of half a minute, so the programme
  keeps its dynamics. The hiss of a weak station comes after it and isn't levelled
  ([`audio::loudness`](../crates/nac-broadcast/src/audio/loudness.rs)).
- **The reception.** Below 30 dB SNR the sound blends to mono (fully by 20 dB) and hiss rises.
  From 12 to 3 dB SNR the soft mute fades the programme to silence. The hiss remains
  audible on FM. The emulator uses 20 dB maximum attenuation for the hiss, the default of the
  related NXP TEF668X (user manual, FM soft mute maximum attenuation). The corresponding
  Dirana3 setting is unknown. AM plays in mono with a 4.5 kHz bandwidth.
- **Where it plays.** On the PC's default output device, beside what QEMU plays of the sound
  cards; or into a WAV file (`nac-broadcast serve --sound <file.wav>`), to listen to a test run
  afterwards. (On Linux, building it needs ALSA's development files, e.g. `alsa-lib-devel` or
  `libasound2-dev`, for the audio output library.)
- **When the network fails.** A stream that sends nothing for 10 s ends, and is fetched again
  after 5 s, then less and less often (up to 5 minutes); one that keeps failing is looked up
  in the directory again. A change of station ends the old stream at once.

**Streams.** A programme's stream is looked up by its name in radio-browser.info's community
directory (whose accumulated directory metadata is dedicated to the public domain): of the
entries with that name, the broadcaster's own playable stream wins (the name matching, the
stream on the broadcaster's own domain, MP3 over AAC, Germany over elsewhere, then the
listeners' votes). HLS playlists and HE-AAC are not taken: the player decodes MP3 and AAC-LC
(Symphonia, pure Rust). The repository ships a prefetched stream table in
`crates/nac-broadcast/data/streams.tsv` (factual stream URLs, codec and bitrate only, refreshed
by `nac-broadcast streams` / `make radio-data`). At run time, lookup checks the local cache
(`nactwin-data/broadcast/streams.tsv` or `--streams`) first, then the bundled table, and falls
back to live radio-browser.info lookup when a programme is missing or a shipped URL keeps
failing, writing only live results and overrides to the local cache. Only the host reaches the
internet, for the directory and the streams; nothing in the guest gets a network.

## Using it

**The app.** `nactwin` uses the bundled transmitter catalogue and stream table out of the box.
If `nactwin-data/broadcast/transmitters.tsv` exists (for example, refreshed with `nac-broadcast
import --catalogue <that file>`), it overrides the bundled catalogue; if an override file is
unreadable or malformed, `nactwin` logs the error, shows a notice once, and falls back to the
bundled catalogue. A file from an older import has no `TMC` column, so its stations carry no
[traffic](#simulated-traffic); import it again. The car is parked at the place in
`nactwin-data/settings.json`, for both the GNSS receiver and the radio:

```json
{ "place": { "latitude": 53.5531, "longitude": 9.9925, "altitude": 8 }, "radio_sound": true }
```

(the example is the default: Hamburg's Jungfernstieg), or for one run
`nactwin --place <lat>,<lon>`. The sound plays on the PC's default output device;
`"radio_sound": false`, or `--radio-sound off` for a run, turns it off (the radio still
receives); `--radio-sound <file.wav>` records it instead, and `--quiet` keeps the unit's own
sound off too (test runs).

**A machine started with `nac-boot`.** `nac-boot` prints the radio link's port beside the
position link's; serve both (passing `--catalogue` is optional and overrides the bundled
catalogue):

```sh
nac-broadcast serve 53.5503,9.9920 \
  --radio 127.0.0.1:<radio port> --position 127.0.0.1:<position port> --sound radio.wav
nac-broadcast serve 50.35,8.85 ... --drive-to 50.7974,9.4612 --speed 120   # drive somewhere
nac-broadcast at 53.5503,9.9920                                             # what is on air
```

In the guest, `journalctl -u nac-emu-dirana` shows the sets arriving and each tuner's
frequency, with the name of the station it decodes.

## Status

- The [FM station list and seek](dirana.md#fm-station-list-and-seek) work through the HMI.
- Phase diversity reserves the second tuner whenever the first tuner's field strength sits at or
  below the shipped calibration's release threshold (45 dBµV, i.e. 90 in the chip's 0.5 dBµV
  units above 0 dBµV, level register 106). On a strong local station in Hamburg (above 45 dBµV
  with clean SNR), phase diversity releases the second tuner to scan the band; on a weak station
  or empty channel away from a strong neighbour it stays reserved until a strong station is tuned.
- Traffic messages come over the second tuner. After its sweep of the band the AM/FM core stops at
  each programme it found: two seconds at one that sends no RDS 3A group for ALERT-C (AID
  `0xCD46`), ten at one that does. Every 15 seconds it leaves for another frequency of the
  programme playing. Then the navigation picks a station with traffic messages and the tuner
  stays there. With all of Hamburg's stations on air this takes until about three and a half
  minutes after the start, and longer the more stations carry `TMC`.
- Early audio tunes the first tuner to 97.7 MHz on a fresh unit. With the local catalogue and
  the ITU-R BS.412-9 adjacent-channel rejection, the model hears only noise in both Hamburg
  (Berlin at 256 km falls well below the 14.3 dBµV noise floor) and Frankfurt (51.7 dBµV from
  97.6 MHz at 3 km drowns 97.7 MHz at 94 km).
- Early audio connects the first tuner to the primary channel. On a fresh unit the sound
  starts about 25 dB below full scale after amplification. Volume 0 silences the output.
- Whether the AM/FM core follows a programme to an alternative frequency as the car drives
  (with the first tuner, which it uses for the station playing) depends on its station being
  set through the HMI; driving changes the levels, SNR, stereo and RDS of what the tuners
  receive.
- The catalogue is as current as Wikipedia's articles, and a few transmitters lack a PI there
  (no RDS). The propagation model knows no terrain: a valley or the far side of a hill receives
  as the average does.
