# fbxcon: real Maya constraint files

Two FBX 7.5 ASCII files written by Maya 2020, copied unedited from the ufbx
repository's `data/` directory (https://github.com/ufbx/ufbx):

| File | Content |
|---|---|
| `maya_constraint_zoo_7500_ascii.fbx` | Two skeletons, one constraint of each mapped kind: point, orient, scale, parent (`Parent.Offset R` 0,0,90), aim (object up, `RotationOffset` 0,0,3; and `AffectY` 0), and a 3-bone IK handle with a pole object |
| `maya_constraint_multi_7500_ascii.fbx` | A Position constraint on a Null blending `TargetA` (weight 100) and `TargetB` (weight 200) |

**Licence.** The ufbx repository's `LICENSE` offers its contents under two
licences at the user's choice: MIT, or public domain (the Unlicense). The
`data/` directory has no licence file of its own, so the repository licence
applies; Bonewrite uses these files under the Unlicense alternative.

Used by `formats/fbx/src/tests_maya.rs` and, as copies, by
`crates/conformance/tests/fbx_constraints.rs` (`tests/samples/fbxcon`).
