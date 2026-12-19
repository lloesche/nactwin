# Bundled radio data

Default FM transmitter catalogue and prefetched live stream table compiled into `nac-broadcast`
(`src/bundled.rs`) so `nactwin` and `nac-broadcast` work out of the box.

| File | Role | Source | License |
| --- | --- | --- | --- |
| `transmitters/transmitters.tsv` | FM transmitter sites across Germany and neighbouring countries (frequency, coordinates, estimated antenna height, ERP, polarisation, pattern, RDS PI/PS, programme, site) | Adapted from German Wikipedia articles on transmitter sites ([de.wikipedia.org](https://de.wikipedia.org)) | [CC BY-SA 4.0](transmitters/LICENSE) (attribution in [`transmitters/ATTRIBUTION.md`](transmitters/ATTRIBUTION.md)) |
| `streams.tsv` | Factual live stream URLs (`programme`, `url`, `codec`, `bitrate`) prefetched for programmes in `transmitters.tsv` | [radio-browser.info](https://www.radio-browser.info/) community directory | Public domain (directory metadata dedicated to the public domain by radio-browser.info; stream URLs and technical parameters are facts) |

Keep `transmitters/LICENSE` and `transmitters/ATTRIBUTION.md` alongside any redistribution of
the transmitter catalogue (`make runtime` and `make dist` copy both into
`licenses/transmitters/`).

## Refreshing

```sh
make radio-data
```

This runs `nac-broadcast import` (updating `transmitters/transmitters.tsv` and
`transmitters/ATTRIBUTION.md`) followed by `nac-broadcast streams` (refreshing `streams.tsv`).
A local `nactwin-data/broadcast/transmitters.tsv` overrides the bundled catalogue at run time;
`nactwin-data/broadcast/streams.tsv` caches live fallback lookups and local overrides on top of
the bundled stream table.
