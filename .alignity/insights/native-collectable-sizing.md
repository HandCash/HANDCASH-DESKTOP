---
name: native-collectable-sizing
when: changing native Collectables shelves or card grids
---
Native issuer/items stacks must be non-shrinking flex columns, not constrained grid tracks; open shelves must contain the full square-card height, and item grids need full width.
Geometry tests must include the real Collect scope, scroll body and nested open shelf, checking card containment as well as square media, multiple columns and scrolling.
