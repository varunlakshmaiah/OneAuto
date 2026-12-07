# Languages: Kannada, Hindi, Tamil, Telugu and Bengali

What works, where you set it, and what stays English. Software complete and tested with generated pictures and unit
tests; **not tried on a Pi, and the spoken prompts have not been reviewed by a native speaker** (see "Help wanted").

## What is covered

| Where | Languages | Setting |
|---|---|---|
| Map labels (places, roads, POIs) | Latin, Hindi (Devanagari), Kannada, Tamil, Telugu, Bengali | Settings > Connections > Offline maps > **Map label language** (`[map] label_language`) |
| Names you or the car supply (saved and recent places, search results, track, artist and album tags, Wi-Fi names, phone names) | the same | none: drawn in whatever script the text is in |
| Spoken directions | Hindi, Kannada, Tamil, Telugu (and English) | Settings > Connections > Offline maps > **Spoken directions language** (`[speech] language`, default English) |
| The screen's own words (menus, buttons, settings) | English only | not translated |

## Map labels

**Changed in 0.19.0:** the default (`auto`) now shows the local-script name where the map has one and the font draws it; set **Map label language** to *English* (`[map] label_language = "english"`) for the old all-Latin look.

OpenStreetMap places often carry several names: `name` (the local one), `name:en`, and sometimes `name:kn`, `name:hi`,
`name:ta`, `name:te`, `name:bn`. **Map label language** chooses:

- **Automatic** (default): the local name where the map can draw it, otherwise the English one.
- **Local names**: `name`, then the regional ones, and English only if nothing else exists.
- **English**: `name:en` first, then the local name where there is no English one.

A name is always drawn if any of its candidates can be: a place that has only a Kannada name is labelled in Kannada
even in English mode, rather than left blank. A script with no font (Gujarati, Malayalam, Punjabi, ...) is skipped, not
shown as boxes. Tiles are cached per language, so changing it redraws the map as tiles are asked again.

Letters are shaped: conjuncts, reordered vowel signs and marks come out as a reader of the script expects (the pictures
are in `target-renders/languages` after `tools/ui-preview.sh`, see below). Collision handling, halos and the "never cut
at the tile's edge" rule are the same as for English.

## Fonts

Noto Sans (SIL Open Font License 1.1), the Regular weight, hinted, unmodified, from the Noto project's own release
(`crates/oneauto/ui/fonts/indic`, licence text beside them):

| Script | File | Size |
|---|---|---|
| Devanagari | NotoSansDevanagari.ttf | 244 KB |
| Kannada | NotoSansKannada.ttf | 182 KB |
| Tamil | NotoSansTamil.ttf | 74 KB |
| Telugu | NotoSansTelugu.ttf | 235 KB |
| Bengali | NotoSansBengali.ttf | 143 KB |

878 KB in all (about 0.9 MB before the squashfs compresses it). They are compiled into two programs and read only when
used: the map helper (`oneauto-maps`, started on demand; the font pages are touched the first time a label in that
script is drawn) and the UI (registered with Slint's font collection as the fallback face of each script, with the
theme's fonts at tier 2, after the first frame; the cost of registering them is not measured on a Pi). Nothing is added
before the first frame.

## Spoken directions

Pick the language under Settings > Connections > Offline maps > **Spoken directions language**. The phrases are in
each language's own script and are spoken by the espeak-ng voices `hi`, `kn`, `ta`, `te` that the image already carries
(`oneauto-speech`'s `indic.rs` has every word in one table per language). Covered: the turns (left, right, slight, sharp,
U-turn, keep, merge, straight), the roundabout's exit (first to tenth by word, then by number), the distance ahead in
metres or kilometres (a kilometre and a half is said "1 kilometre 500 metres"; feet and miles for the imperial unit),
"you have arrived", "stop reached", "speed limit 50" and "recalculating" (also said when you leave the route). Numbers
are digits: espeak-ng reads them in the voice's own language. Street names are spoken as the map spells them, so an
English street name is read by a Kannada voice with Kannada pronunciation rules.

The language is a setting of the prompts only; the map, the on-screen guidance text and the rest of the UI do not change.

## Help wanted

The Hindi, Kannada, Tamil and Telugu sentences were written for this project and checked only for shape (every phrase
non-empty, in the right script, with its number and no template left over). A native speaker's review is owed, mostly
for word choice ("stop reached", "merge"), the Telugu and Kannada forms for "towards a street", and how espeak-ng's
voices read the digits. The words are all in `crates/oneauto-speech/src/indic.rs`: a pull request that changes a string
is the whole fix.

## Looking and listening on your computer

- Pictures: `tools/ui-preview.sh` (all screens) and `ONEAUTO_RENDER_DIR=... cargo test -p oneauto --test map --
  --ignored render_indic_names` (the Search page with saved places in the five scripts), and `cargo test -p
  oneauto-mapread` with `ONEAUTO_RENDER_DIR` set for the map labels (`labels-*.png`, `vector-dense-indic-z15.png`).
- Sound: `tools/speech-wav.sh` renders every prompt of every language to WAV files with espeak-ng in a throwaway
  Docker container.

## Troubleshooting

- *A name shows as empty space on the map*: its script has no font here (see above); switch **Map label language** to
  English, or the map may have no English name for it.
- *The spoken language did not change*: the setting applies at the next prompt; with Voice prompts off nothing is said.
  A language needs its espeak-ng data in the image: `hi`, `kn`, `ta` and `te` are in the standard one.
- *Names on screen show boxes*: a script outside the five (the UI's fonts are the same list).
