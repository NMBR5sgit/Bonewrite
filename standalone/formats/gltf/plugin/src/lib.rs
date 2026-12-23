//! Dynamic-library form of the glTF plugin: the same entry points as the
//! built-in registration, exported as `rig_*` C symbols.

bw_plugin_abi::export_plugin!(fmt_gltf::ENTRY);
