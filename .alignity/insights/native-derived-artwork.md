---
name: native-derived-artwork
when: displaying derived 1Sat or BNT artwork in the Aeon-native shell
if: native-desktop/crates/handcash-app/src/ui/artwork.rs
---
Aeon paints typed ImagePixels, not img src: use ArtworkImage for derived media and decode off-thread with bounded fetch/cache limits.
Prefer resolved inscription content and cached deploy artwork over origin fallback URLs; display metadata never establishes custody or authenticity.
