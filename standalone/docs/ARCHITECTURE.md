# Architecture (spec §9.2) — PROPOSED

```mermaid
flowchart TB
  subgraph UI["Viewport & UI (thin) — bw_app (egui), bw_render (wgpu)"]
    WS[Workspaces: Import / Rig / Skin / Test / Export]
    VP[Viewport: mesh, bones, heatmap, gizmos, picking]
  end
  CLI["bw_cli — `bonewrite --headless`"]
  subgraph SVC["Application services — bw_core"]
    CMD[Command + transaction layer\nundo/redo journal, autosave]
    VAL[Validation + fidelity report]
    ORCH[Import/export orchestration\nprogress + cancellation]
  end
  subgraph ENG["Geometry & rigging engine (headless)"]
    RIG[bw_rig: skeleton ops, templates,\nmirror, IK, constraints, mech joints]
    SKIN[bw_skin: LBS/DQS, heat, voxel,\nenvelope, rigid, weight tools]
  end
  IR[(bw_ir: IrScene canonical model\nUISG: RH, Y-up, meters)]
  PROJ[bw_project: .bonewrite ZIP+JSON+bin\nschema migrations]
  subgraph HOST["Plugin host — bw_plugin_host"]
    REG[Registry + capability gate + manifest]
    NAT[Native C-ABI loader (libloading)]
    WASM[WASM tier (wasmtime) — M6]
    WRK[Worker process isolation — M4]
  end
  subgraph PLUG["Format & feature plugins (C ABI RIG_API_VERSION 3, accepts 1 and 2)"]
    GLTF[fmt_gltf] FBX[fmt_fbx (ufbx read + in-house write)] OBJ[fmt_obj] STL[fmt_stl] TPL[templates] THIRD[third-party .rigplugin]
  end
  WS --> CMD
  VP --> CMD
  CLI --> CMD
  CMD --> RIG & SKIN
  RIG & SKIN --> IR
  CMD --> IR
  VAL --> IR
  ORCH --> REG
  REG --> NAT & WASM
  NAT --> WRK
  NAT --> PLUG
  WASM --> PLUG
  CMD --> PROJ
  PROJ --> IR
```

Dependency rule: arrows point inward. `bw_ir` depends on nothing project-internal; core/engine crates never depend on UI, renderer, or any format crate. Formats are reachable only through the plugin registry (spec §9.1, §19).

Data flow for an import: UI/CLI → `ORCH` probes plugins (magic bytes, then extension) → selected importer runs (worker process from M4) → returns IR fragment + fidelity report → `CMD` commits it as one undoable transaction → viewport refreshes from IR.

Export: `VAL` runs exporter `validate` (pre-flight) + capability matrix → loss report shown (Dropped/Error prominent) → user confirms → exporter `write` → optional re-import verification (§6.5.4).
