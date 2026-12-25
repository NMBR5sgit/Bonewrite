//! Dynamic-library form of the MMD (PMX / PMD / VMD) plugin: the same entry
//! points as the built-in registration, exported as `rig_*` C symbols.

bw_plugin_abi::export_plugin!(fmt_pmx::ENTRY);
