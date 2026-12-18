# Instrument cluster fonts

Bundled static fonts and placement map for the ten variable text fields on the 12-inch
panoramic instrument cluster (`src/dashboard/cluster_fonts.rs`).

| File | Role | Source | License |
| --- | --- | --- | --- |
| `ScienceGothic/Cluster260-Regular.ttf` | Figures and gear (`temperature`, `clock`, speed scale, `gear`, `speed`, `trip`, `odometer`) — static instance of Science Gothic (`wght=260`, `wdth=115`) | [Science Gothic](https://github.com/googlefonts/science-gothic) via [Google Fonts](https://github.com/google/fonts/tree/main/ofl/sciencegothic) | [SIL OFL 1.1](ScienceGothic/OFL.txt) |
| `Questrial/Questrial-Regular.ttf` | Radio station, audio source labels (`radio`) and opt-in guidance pane text | [Questrial](https://github.com/googlefonts/questrial) via [Google Fonts](https://github.com/google/fonts/tree/main/ofl/questrial) | [SIL OFL 1.1](Questrial/OFL.txt) |
| `Cluster-layout.json` | Scene-coordinate placement boxes, path replacement ranges, face keys, alignments and colours for all ten fields on the 2688 × 1512 cockpit canvas | Commissioned cockpit artwork package | MIT (like the rest of the repository) |

Both font files are visual matches to the cockpit artwork rather than the car's original
unidentified typeface. Keep `OFL.txt` alongside each font family when redistributing.
