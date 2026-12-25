//! Dynamic-library form of the X3D / VRML importer: the same entry points
//! as the built-in registration, exported as `rig_*` C symbols.

bw_plugin_abi::export_plugin!(fmt_x3d::ENTRY);
