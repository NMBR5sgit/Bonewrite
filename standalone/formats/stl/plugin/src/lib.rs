//! Dynamic-library form of the STL plugin: the same entry points as the
//! built-in registration, exported as `rig_*` C symbols.

bw_plugin_abi::export_plugin!(fmt_stl::ENTRY);
