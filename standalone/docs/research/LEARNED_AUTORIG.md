# Learned auto-rigging: research findings (2026-12-25)

Status: research note for the owner, not a decision. The decision request is ADR-0066 (PROPOSED).
Scope: spec §11.3 "Stage C — learned auto-rigging" (optional), §7.8 "AI-assisted auto-riggers (optional plugin category)", §12.4 "Check each research auto-rigger's licence before bundling", and the open `suggester` plugin kind (`RIG_KIND_SUGGESTER`, `crates/plugin-abi/src/lib.rs:53`). The kind is accepted in manifests, but ABI v1–v3 have no entry points for it (`PLUGIN_GUIDE.md:27`).

Every licence, requirement and accuracy figure below links to its source. Text marked **assessment** is my own engineering judgement, not a cited fact. None of this is legal advice. Copyright in model weights trained on third-party data is legally unsettled. Where a dataset's terms restrict ML training, or restrict commercial use of anything derived from it, this note treats that as a blocker for bundling, whatever licence the weights file declares.

## 1. What Bonewrite already has (the baseline a learned method must beat)

- **Stage A/B are deterministic and geometric** (ADR-0030, ADR-0031): symmetry, profile, a geodesic Reeb-graph curve skeleton with chain classification (legs, arms, wings, head, tail, jaw, repeated chains), a humanoid landmark fit to the built-in biped template, region and template fits, and rigid parts.
- On the M7 corpus the curve skeleton reaches a mean joint error of 1.9–3.3 % of item size on humanoid, quadruped, snake, spider and bird. A featureless blob is correctly kept below Medium confidence (ADR-0031 "Measured").
- **Weights** (ADR-0019, ADR-0040): BBW, heat diffusion, geodesic voxel and envelope, with an always-succeeding fallback chain and rigid binding. The solvers are deterministic by construction: f64, sequential faer, and no iteration over hash maps.
- **Proposal model**: every suggestion is a `Proposal` with confidence, metrics, evidence, warnings, a preview and one undoable `Cmd`. `bw_autorig::eval` already scores proposals against reference rigs. It measures joint error, structure, joints inside the volume, symmetry pairing, weight validity and deformation quality.

So a learned method would add the following (**assessment**):
1. Semantic priors on shapes where geometry alone is ambiguous: fused limbs, characters lying down or in arbitrary poses, accessories versus anatomy, finger and toe placement.
2. Possibly better weights on stylised characters, because the methods learn from artist-made skins.

It would not add editability, determinism or graceful failure. Bonewrite already has those, and they must be kept.

## 2. Candidate methods

Legend: **J** = joints, **H** = hierarchy/topology, **W** = skin weights, **T** = template-bound (fixed bone set).

| Method | Predicts | Inputs / category | Code licence | Weights licence | Training data and its terms | Runtime (as documented) | ONNX |
|---|---|---|---|---|---|---|---|
| **Pinocchio** (Baran & Popović, SIGGRAPH 2007) — classic, not learned (max-margin-tuned penalty weights only) | J (embeds a given skeleton) + W (heat diffusion) | Must be "the boundary of a connected volume", in roughly the skeleton's pose and orientation and proportions [paper](https://people.csail.mit.edu/ibaran/papers/2007-SIGGRAPH-Pinocchio.pdf); good rig for 13 of 16 unseen test characters, the other 3 needed one joint hint (same) | Unclear: reported as LGPL-2.1 by [one project](https://github.com/fernandotonon/QtMeshEditor/commit/0f2547e566a9f1b8d72d9f6fa4a5f45576cf8b76) and as GPL in a [2010 forum post](https://blenderartists.org/t/pinocchio-blender-intergration/468344); not verified at source | n/a | n/a | "under a minute" on a 2007 PC (paper) | n/a |
| **RigNet** (SIGGRAPH 2020) | J + H + W, template-free | Mesh (graph net with geodesic features); trained/evaluated on ModelsResource-RigNetv1, 2,703 models [README](https://github.com/zhan-xu/RigNet) | **GPL-3.0** [repo](https://github.com/zhan-xu/RigNet) | Google Drive checkpoints, no separate licence (README) | Models from *The Models Resource*: game rips whose site says "These resources are all copyrighted works and as such, cannot be used in any commercial project" [help](https://models.spriters-resource.com/page/help/), [ToU](https://models.spriters-resource.com/page/tou/) | CUDA 10/11 + PyTorch Geometric (README); ~120 s per shape on an A100 per [RigAnything Tab. 1](https://arxiv.org/html/2502.09615) | Not provided; GMEdgeConv/mean-shift partly exportable (**assessment**) |
| **Neural Blend Shapes** (SIGGRAPH 2021) | J + W + corrective blend shapes, T (biped) | Upright, front-facing T-pose biped; non-manifold edges must be deleted [paper](https://arxiv.org/abs/2105.02451) | Custom BSD-2-style "All rights reserved" text + MIT MeshCNN part [LICENSE](https://github.com/PeizhuoLi/neural-blend-shapes/blob/main/LICENSE) | Google Drive, no separate licence [README](https://github.com/PeizhuoLi/neural-blend-shapes) | Trained on SMPL + MultiGarment (paper §5.1.1); the SMPL-Model licence is non-commercial and "prohibits the use of the Software to train methods/algorithms/neural networks/etc. for commercial use" [SMPL licence](https://smpl.is.tue.mpg.de/modellicense.html) | PyTorch, CPU environment provided (README) | Not provided |
| **TARig** (C&G 2023) | J (template + adaptive auxiliary) + H + W, humanoid | Humanoid mesh; ~40 s per shape on an A100 [RigAnything Tab. 1](https://arxiv.org/html/2502.09615) | **GPL-3.0** (stated in README) [repo](https://github.com/jingma-git/TARig-1) | Not separately licensed | Annotated dataset by Google-form request (README) | — | Not provided |
| **MagicArticulate** (CVPR 2025) | J + H (autoregressive); weights in the paper, released checkpoints are **skeleton only** [README](https://github.com/Seed3D/MagicArticulate) | Arbitrary category; Michelangelo shape encoder | Apache-2.0 [repo](https://github.com/Seed3D/MagicArticulate) | Apache-2.0 [HF](https://huggingface.co/Seed3D/MagicArticulate); **also requires Michelangelo checkpoints**: HF card says LGPL-3.0 [HF](https://huggingface.co/Maikou/Michelangelo), the code repo is GPL-3.0 [repo](https://github.com/NeuralCarver/Michelangelo) | Articulation-XL2.0 (48K models filtered from Objaverse-XL), card CC-BY-4.0 [HF](https://huggingface.co/datasets/Seed3D/Articulation-XL2.0); but "Individual objects in Objaverse-XL are licensed under different licenses" [Objaverse-XL](https://huggingface.co/datasets/allenai/objaverse-xl), and Objaverse 1.0 includes 77K CC-BY-NC(-SA) objects [Objaverse](https://huggingface.co/datasets/allenai/objaverse) | CUDA 11.8 + flash-attn 2.6.3 (README) | Not provided |
| **UniRig** (SIGGRAPH 2025, VAST-AI/Tsinghua) | J + H (Skeleton Tree Tokenization, autoregressive) + W (Bone-Point Cross Attention) [arXiv](https://arxiv.org/abs/2504.12451) | Arbitrary category; paper claims +215 % rigging accuracy and +194 % motion accuracy on its own benchmarks (abstract) | MIT [repo](https://github.com/VAST-AI-Research/UniRig), but contains `src/model/michelangelo/LICENSE` = **GPL-3.0**; requirements include `bpy==4.2` (Blender, GPL) and `flash_attn` [requirements](https://github.com/VAST-AI-Research/UniRig/blob/main/requirements.txt) | MIT [HF](https://huggingface.co/VAST-AI/UniRig). Released: a skeleton checkpoint trained on Articulation-XL2.0 and a RigNet-data checkpoint; full Rig-XL/VRoid checkpoints "⏳" (README) | Articulation-XL2.0 (Objaverse-XL objects, see above), Rig-XL incl. a `mixamo` and a `vroid` split (HF datalist files), ModelsResource | "CUDA-capable GPU (>8GB VRAM)" [HF card](https://huggingface.co/VAST-AI/UniRig); spconv + torch_scatter | **Third-party** ONNX export exists: ~2.9 GB in 5 graphs, run by a C++ tool on ONNX Runtime [baker76/riggen-models](https://huggingface.co/baker76/riggen-models) (not verified by me) |
| **SkinTokens / TokenRig** (TOG 2026, UniRig successor) | J + H + W in one autoregressive sequence [arXiv](https://arxiv.org/abs/2602.04805) | Arbitrary; skin L1 0.0150–0.0178 vs UniRig 0.0297 and Puppeteer 0.0278 on Articulation 2.0 (paper Tab. 4) | MIT [repo](https://github.com/VAST-AI-Research/SkinTokens) | MIT [HF](https://huggingface.co/VAST-AI/SkinTokens), ~1.6 GB | "ArticulationXL 2.0 (70%), VRoid Hub (20%), and ModelsResource (10%)" (HF card) | "NVIDIA GPU with at least 14 GB" (HF card); Qwen3-0.6B backbone | Not provided |
| **RigAnything** (SIGGRAPH/TOG 2025, Adobe) | J + H (autoregressive + diffusion) + W, template-free, arbitrary pose [arXiv](https://arxiv.org/html/2502.09615) | Arbitrary; on the humanoid subset IoU 0.886 vs TARig 0.603 vs NBS 0.337 (Tab. 4); ~2 s on an A100 (Tab. 1) | **Adobe Research License: noncommercial research only** [LICENSE](https://github.com/Isabella98Liu/RigAnything/blob/main/LICENSE.md) | Same Adobe licence file shipped with the checkpoint [HF](https://huggingface.co/Isabellaliu/RigAnything) | RigNet data + Objaverse (abstract) | CUDA (`cuda:0`) (README) | Not provided |
| **Make-It-Animatable** (CVPR 2025 Highlight) | J + W + pose-to-rest, **T** (fixed humanoid skeleton) [arXiv](https://arxiv.org/html/2411.18197v3) | Humanoid only, any pose; meshes or Gaussian splats; "less than 1 second" (abstract) | MIT [repo](https://github.com/jasongzy/Make-It-Animatable) | Apache-2.0 [HF](https://huggingface.co/jasongzy/Make-It-Animatable) | **Trained on Mixamo** (README). Mixamo Additional Terms §1: no use of Mixamo content "to directly or indirectly create, train, test, or otherwise improve any machine learning algorithms … models, or weights" [Mixamo terms](https://wwwimages2.adobe.com/content/dam/cc/en/legal/servicetou/Mixamo-Addl-Terms-en_US-20210623.pdf). v2 switches to a Hunyuan3D 2.1 ShapeVAE backbone (README) | Trained on an A100 80G; inference sub-second on GPU (paper §S4.1) | Not provided; perceiver-style, non-autoregressive, the most export-friendly of the set (**assessment**) |
| **HumanRig** (CVPR 2025 Highlight) | J + W, humanoid (22-joint Mixamo-style list on the dataset card) | Humanoid | MIT [repo](https://github.com/c8241998/HumanRig) | Released weights not confirmed | Dataset **CC-BY-NC-4.0** [HF](https://huggingface.co/datasets/jellyczd/HumanRig) | — | — |
| **Puppeteer** (NeurIPS 2025 Spotlight) | J + H (autoregressive) + W (topology-aware joint attention) + animation [arXiv](https://arxiv.org/abs/2508.10898) | Arbitrary | Apache-2.0 [repo](https://github.com/Seed3D/Puppeteer) | Apache-2.0 [HF](https://huggingface.co/Seed3D/Puppeteer); the **skinning stage requires PartField checkpoints** (skinning README), whose NVIDIA licence §3.3 says "only may be used or intended for use non-commercially" [PartField](https://github.com/nv-tlabs/PartField/blob/main/LICENSE); the skeleton stage uses Michelangelo (above) | Articulation-XL2.0 (+ diverse-pose subset) | CUDA 11.8, flash-attn, pytorch3d (README) | **Third-party** ONNX export (Michelangelo encoder, OPT-350M decoder, skinning net) [syntverk](https://huggingface.co/syntverk/syntverk-mesh-models) (not verified) |
| **Newer, 2026** | SPRig: fine-tuning for pose-invariant rigs, code "will be made publicly available" [arXiv](https://arxiv.org/abs/2602.12740); Rigel3D: generates rigged assets from images, not post-hoc rigging [arXiv](https://arxiv.org/abs/2605.13129) | — | — | — | — | — | — |

### What the table says

1. **No method has both redistributable weights and clean training data.** The best on paper are UniRig and SkinTokens (MIT code and MIT weights), but:
   - their training data includes Objaverse-XL objects under per-object licences, among them non-commercial ones;
   - they include ModelsResource game rips, which that site says may not be used commercially;
   - UniRig's Rig-XL also has Mixamo and VRoid splits;
   - the UniRig tree vendors a GPL-3.0 Michelangelo copy and depends on `bpy` at runtime.

   Puppeteer and MagicArticulate carry Apache-2.0 weights, but they depend on Michelangelo (GPL/LGPL). Puppeteer's skinning also depends on PartField, which is non-commercial.
2. **Several are explicitly non-commercial or copyleft:** RigAnything (Adobe research licence), RigNet and TARig (GPL-3.0, incompatible with an MIT/Apache app if linked or bundled), NBS (SMPL training terms) and HumanRig (CC-BY-NC data).
3. **Make-It-Animatable is the fastest and most CPU-friendly** (sub-second, non-autoregressive), but it is humanoid-only and Mixamo-trained against Adobe's explicit ML ban.
4. **Every current arbitrary-category method is GPU-first.** UniRig needs more than 8 GB of VRAM and SkinTokens at least 14 GB, on a CUDA, flash-attn and spconv stack. None of them documents CPU inference. The only CPU-capable paths are third-party ONNX exports of 0.8–2.9 GB.

## 3. Inference in Rust without Python

| Runtime | Licence (crate) | Status | CPU | GPU | Fit for these models (**assessment** unless cited) |
|---|---|---|---|---|---|
| **`ort`** (ONNX Runtime bindings) | MIT OR Apache-2.0 ([crates.io](https://crates.io/crates/ort); GitHub shows Apache-2.0 [repo](https://github.com/pykeio/ort)); ONNX Runtime itself MIT [repo](https://github.com/microsoft/onnxruntime) | 2.0.0-rc.15 (2026-10-19), still pre-1.0 on crates.io; tracks ORT 1.31 (README badge); ORT 1.32.0 released 2026-11-13 [release](https://github.com/microsoft/onnxruntime/releases/latest) | Full ONNX op set | CUDA, CoreML and others via features [docs](https://ort.pyke.io/perf/execution-providers); **DirectML is in "sustained engineering"**, new work goes to Windows ML [MS docs](https://onnxruntime.ai/docs/execution-providers/DirectML-ExecutionProvider.html) | Best op coverage. Native C++ library: by default `ort` uses pyke's own prebuilt ORT builds; static linking or `load-dynamic` are options [linking](https://ort.pyke.io/setup/linking). The official ORT CPU archive is 13.4 MB on Linux and 96.9 MB zipped on Windows; the CUDA builds are 245–465 MB (release assets). Has `with_deterministic_compute` [docs.rs](https://docs.rs/ort/latest/ort/session/builder/struct.SessionBuilder.html) |
| **`tract`** (Sonos) | MIT OR Apache-2.0 [LICENSE](https://github.com/sonos/tract/blob/main/LICENSE) | 0.23.12 (2026-12-18), active | Pure Rust, ONNX and NNEF [README](https://github.com/sonos/tract) | CUDA, Metal, WebGPU (README) | Small and self-contained; also runs in WebAssembly. Good for small CNNs and transformers. For 1 GB+ autoregressive decoders with KV caches and scatter-heavy point ops, op coverage and speed have to be proven per model |
| **`candle`** (Hugging Face) | MIT OR Apache-2.0 [crates.io](https://crates.io/crates/candle-core) | 0.11.1 (2026-10-31), active | Pure Rust | CUDA, Metal | Best for hand-porting transformer models (Qwen3-like TokenRig, OPT decoders) from safetensors. `candle-onnx` is a partial evaluator and needs `protoc` [README](https://github.com/huggingface/candle/tree/main/candle-onnx). A port means re-implementing the encoder (PTv3/spconv for UniRig: hard) |
| **`burn`** + `burn-onnx` | MIT OR Apache-2.0 [crates.io](https://crates.io/crates/burn) | burn 0.22.1 (2026-12-21) | `ndarray` and other CPU backends | wgpu, CUDA | `burn-onnx` turns ONNX into Rust source plus a weights file, with "no ONNX runtime to ship" [README](https://github.com/tracel-ai/burn-onnx); op support is listed in its `SUPPORTED-ONNX-OPS.md`. Attractive for a single fixed model, but each model becomes generated code in the tree |

**Ops these models need (assessment from the cited architectures):**
- Graph and edge convolutions (RigNet, TARig: gather, scatter-reduce, kNN).
- Sparse 3D convolution (UniRig's Point Transformer V3 encoder uses spconv; there is no standard ONNX op for it).
- Perceiver-style cross-attention over point samples (Michelangelo, 3DShape2VecSet in MIA). This is plain MatMul/Softmax/LayerNorm and exports easily.
- Autoregressive decoder loops with KV caches (UniRig, MagicArticulate, Puppeteer, SkinTokens, RigAnything). These export as a step graph and need a host-side sampling loop.
- RigAnything also runs a diffusion head per joint.

Only `ort` covers all of these today without a per-model port. `tract` and `burn` are plausible for MIA-style or perceiver encoders. `candle` is plausible for a hand port of a Qwen3-style decoder.

**Wasm tier:** a wasm plugin is not a realistic host (**assessment**). ADR-0027 runs wasmtime without threads, without WASI, with relaxed SIMD off and with 32-bit memory. That rules out ≥1 GB weights in a 4 GiB address space and any acceptable speed.

## 4. Product and licensing constraints

- **Bundling with Bonewrite (MIT OR Apache-2.0, ADR-0009).** Nothing in §2 can honestly be bundled today.
  - The code licences are permissive (UniRig, SkinTokens, MIA, MagicArticulate, Puppeteer), but the weights either inherit restricted training data (Mixamo ML ban, ModelsResource non-commercial game rips, Objaverse per-object NC licences, SMPL, HumanRig NC) or require non-commercial or copyleft sub-models (PartField, Michelangelo).
  - RigAnything, RigNet and TARig are excluded outright by their own licences.
  - A permissive licence string on a weights file does not cure restrictions on the data the weights were trained on. At least the Mixamo terms reach "weights" explicitly.
  - THIRD_PARTY.md's allow-list (MIT, Apache-2.0, BSD, ISC, Zlib, CC0, etc.) would also need an ADR for any model data licence.
- **Optional download on first use.** This is technically simple: pin the URL and SHA-256, show the licence text and provenance, require explicit acceptance, store under `<user_data>/models/`, and verify the hash before every load. But it moves the provenance problem rather than removing it. If Bonewrite points users at a specific checkpoint, Bonewrite is still recommending it.
- **"Bring your own model" (BYOM).** This is the honest option.
  - Bonewrite ships the integration surface: a documented suggestion JSON, and later a `suggester` plugin entry point.
  - The user installs a third-party suggester plugin, or runs their own tool, and accepts that model's licence themselves.
  - Bonewrite never downloads, names as default or redistributes weights.
- **Determinism.** Bonewrite's core is deterministic (ADR-0019, ADR-0030).
  - ONNX Runtime CPU parallelises inside operators across `intra_op_num_threads` threads [ORT threading](https://onnxruntime.ai/docs/performance/tune-performance/threading.html).
  - Reports exist of ops whose results vary between runs, e.g. ScatterND [ORT #23396](https://github.com/microsoft/onnxruntime/issues/23396).
  - GPU kernels and CPU ISA-specific kernels can differ in the last bits (**assessment**).
  - Bonewrite should therefore promise determinism only for the host side: same suggestion JSON → byte-identical proposal. It should record the model hash, runtime and settings in provenance, and quantise suggested joints before use.
- **Privacy.** Inference must run locally and offline. A suggester gets no `network` capability by default (ADR-0011 capabilities), and nothing is uploaded. Commercial cloud riggers (spec §7.8: Anything World) are out of scope.
- **Hardware.** "CPU-only must keep working." Any learned path is therefore an extra on top of Stage A/B, never a replacement. Removing it must leave every workflow intact.

## 5. Risks

| Risk | Likelihood | Mitigation |
|---|---|---|
| Shipping or recommending weights with tainted training data (Mixamo, ModelsResource, NC Objaverse objects) | High if bundled | Do not bundle; BYOM only; licence and provenance shown at plugin approval |
| GPL contamination (RigNet, TARig, Michelangelo code, `bpy`) | High for in-process linking | Never link; out-of-process only; BYOM |
| GPU-only models frustrate CPU users | Certain | Learned path optional; Stage A/B is the default and the fallback |
| Non-determinism breaks golden tests | Medium | Tests run on recorded suggestion JSON, not live inference |
| Learned skeletons with bad topology (spurious branches, joints outside the mesh: Rigel3D and SkinTokens list these limitations) | Medium | Host validation (tree, finite, inside-volume share, bone length) and host-computed confidence; the model's own score is shown only as a metric |
| Huge downloads (0.8–2.9 GB ONNX) and maintenance churn (CUDA, flash-attn and spconv pins) | High | Not Bonewrite's burden under BYOM |
| Scope creep (training our own model) | Medium | Explicitly out of scope until a clean dataset exists (Option D) |

## 6. Recommendation

**Recommended: Option B′, "bring your own learned skeleton", with no model shipped.**

1. Bonewrite ships **no** weights, **no** ML runtime in core, and no download button for third-party checkpoints.
2. Bonewrite adds a **learned-suggestion intake**: a versioned JSON (`bonewrite.suggestion/1`: joints, parents, optional names, optional per-joint confidence, optional sparse weights, plus model provenance). The host validates it, turns it into an ordinary `ProposalKind::Skeleton` proposal tagged `autorig:learned`, recomputes confidence with the existing metrics, and computes weights with the **classic solver by default**. Weights from the suggestion are opt-in and validated by `check_skin`.
3. Later, and only if wanted, a **`suggester` plugin entry point** (ABI v4, out-of-process through the worker) lets third parties package e.g. a UniRig or SkinTokens runner. They do this under their own licences, and the user approves it as for any native plugin.

Why not the alternatives:
- **A (ship nothing learned, do nothing)** is honest but leaves the spec §11.3 and `suggester` gap open with no path forward.
- **C (bundle or auto-download a model)** cannot be done honestly today (§4).
- **D (train a Bonewrite model on clean data)**: no clean, rigged, permissively licensed dataset of adequate size is known to me. CC0/CC-BY-only Objaverse subsets lack rigs, and the rigged sets are tainted. It is a research programme, not a slice.

**Explicit decision for the owner** (see ADR-0066):
- **A**: no learned work; close §11.3 as "not pursued".
- **B′ (recommended)**: suggestion JSON intake now (slice 1, no ML dependency, CPU-only), suggester ABI later (slice 2).
- **C**: optional first-use download of a named checkpoint. Not recommended, for the licence reasons above.
- **D**: fund a clean dataset and our own model. Long-term only.

## 7. Local trial: not done, and why

The brief allowed a local run only if a candidate had permissive code **and** weights and ran on CPU. None qualifies:
- UniRig, SkinTokens and Puppeteer document only CUDA GPUs (more than 8 GB and at least 14 GB of VRAM), with flash-attn, spconv and `bpy` stacks.
- The only CPU routes are unverified third-party ONNX re-exports of 0.8–2.9 GB.
- Make-It-Animatable is humanoid-only, and none of the repository's CC0 fixtures is a humanoid (`assets/fixtures/`: chains, cylinder, quadruped, snake, robot arm, pistons). Its weights also come from Mixamo data whose terms forbid ML use.
- RigAnything is research-only.

No venv was created and nothing was downloaded. If the owner wants a qualitative comparison anyway, the honest version is for the owner to run a model themselves, save its output as a suggestion JSON, and feed it through slice 1. That is exactly the BYOM path.
