# pVisor brand assets

`logo.png` is the original, owner-supplied π + Visor artwork. Preserve its
letterforms, colors and relative alignment. It is a raster original; do not
replace it with a traced or font-generated approximation.

Run `python3 docs/overrides/assets/logos/generate.py` from the repository root
with Pillow (tested with 11.0), Adwaita Sans (`AdwaitaSans-Regular.ttf`, variable
optical size and weight) and the Noto Sans CJK variable collection
(`NotoSansCJK-VF.ttc`, SC face 2) installed to regenerate:

- `pvisor-logo.png`: the complete wordmark, with transparent margins trimmed
  and a white backing for legibility in both light and dark README/site themes.
- `pvisor-icon.png`: the original blue π, fitted onto a transparent 512 × 512
  square for the favicon. No lettering is redrawn.
- `pvisor-social.png` and `pvisor-social-zh.png`: 1280 × 630 sharing cards.
  Use the English card for the GitHub repository social preview.
- `pvisor-field.webp`: the text-free 736 × 630 matrix for the responsive
  homepage. The title, version and tagline remain selectable HTML.
- `pvisor-review.gif` and `pvisor-review-zh.gif`: 11-second π field loops.
  Their first frame shows the complete card. Keep these URLs stable for embeds.

The π field samples the original icon's alpha on a 22 × 18 grid. The blue
cells are an illustration, not a count of VMs. Keep the full wordmark, title
and tagline on white. Only release artwork adds a version beside the wordmark.
The [0.5.0 renderer](../../../../.github/releases/0.5.0/render.py) reuses this
layout and animates the same cells for the film.

Check both languages in [the preview sheet](../../../../.github/social-preview.html)
before publishing. Use `pVisor` in copy and `pvisor` for commands. The package
name is `pvisor-sandbox`. Keep the old name only as historical metadata.

The crop coordinates belong to this specific source image. If the source is
replaced, review the crops and inspect the wordmark and favicon before publishing.
The alpha threshold only locates the artwork, ignoring nearly transparent stray
pixels in the original margins; the cropped pixels retain their original alpha.
