# ADR-0007: Skinning and weight generation

Status: PROPOSED (technical)

Context: §6.3 and the skinning-solver contract define a fallback chain, rigid routing for mechanical islands, mandatory post-validation, and LBS/DQS.

Decision: `bw_skin` implements `WeightMethod` trait objects registered like plugins (a `skinning_method` plugin kind can add more). Order: heat diffusion (cotangent Laplacian + per-bone visibility, sparse Cholesky via faer) → geodesic voxel (256³ preview / 512³ final caps) → nearest-bone envelope (always succeeds). Fallback triggers per contract (>10 % non-manifold faces; multi-shell spanning bones; timeout). Rigid islands bypass smooth methods. Every run logs its config and method into the fidelity report; validation always runs after. Deformation: CPU LBS (rayon) baseline, DQS preview toggle; GPU compute later behind a `Deformer` trait. BBW deferred to M7.

Consequences: Deterministic results (fixed iteration order, f64 solves, stable sorting) enable weight goldens; the extension's Python bone-heat outputs serve as cross-check fixtures.
