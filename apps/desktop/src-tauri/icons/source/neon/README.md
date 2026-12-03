# Neon icon art

These are generated images (Gemini 4 Neon image generation), made from the
tamma.dev logo. Generation can't be repeated exactly, so the PNGs here are
the masters, not anything a script can rebuild. `prompts.md` records the
prompts. Its local reference-image paths have been replaced with "the tamma.dev logo".

| File | Role |
| --- | --- |
| `variant-c-1024.png` | **The chosen master**: a raised neon تمّ on a circuit-board tile |
| `variant-c-small-1024.png` | C simplified for 16–32 px: the same glyph and tile with the circuit lines removed. Made from C by `make_small.py` |
| `variant-c-notification-1024.png` | The glyph's silhouette, for the Android status bar. Made from C by `make_small.py` |
| `variant-a-1024.png` | Alternate: neon tubes on a plain dark tile |
| `variant-b-1024.png` | Alternate: glowing glass glyph on a plain dark tile |

To rebuild the derived files after changing C, run
`python3 make_small.py` (it needs Pillow, numpy and scipy). Then regenerate the
icons as described in `../README.md`.
