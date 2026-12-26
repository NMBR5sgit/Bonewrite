//! Native C ABI backend (ADR-0010): statically linked built-ins and
//! `cdylib` packages loaded with libloading run here, in process.

use std::ffi::CString;
use std::path::Path;
use std::sync::atomic::Ordering;

use bw_ir::IrScene;
use bw_plugin_abi::sdk::{c_string, cstr_owned};
use bw_plugin_abi::*;

use crate::adapter::{Adapter, Done, ExportCall, Failure, ImportCall, OpContext, PackageLoader, SuggestCall, absorb_logs};
use crate::manifest::{self, PluginManifest};
use crate::scene_api::{self, HostReport, HostScene};
use crate::services::{self, OpCtx, OpScope};
use crate::{HostError, code_name, display_path};

struct VPtr<T>(*const T);
// SAFETY: vtables are immutable static data of a loaded plugin.
unsafe impl<T> Send for VPtr<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for VPtr<T> {}
impl<T> VPtr<T> {
    fn get(&self) -> &T {
        // SAFETY: non-null checked at registration; library kept loaded.
        unsafe { &*self.0 }
    }
}

/// Entry points of one native plugin.
pub(crate) struct Fns {
    pub info: FnPluginInfo,
    pub init: FnPluginInit,
    pub shutdown: FnPluginShutdown,
    pub get_importer: Option<FnGetImporter>,
    pub get_exporter: Option<FnGetExporter>,
    /// v4; only from a loaded library (statically linked plugins have none).
    pub get_suggester: Option<FnGetSuggester>,
}

impl From<PluginEntry> for Fns {
    fn from(e: PluginEntry) -> Self {
        Self { info: e.info, init: e.init, shutdown: e.shutdown, get_importer: e.get_importer, get_exporter: e.get_exporter, get_suggester: None }
    }
}

pub(crate) struct NativeAdapter {
    importer: Option<VPtr<RigImporterV1>>,
    exporter: Option<VPtr<RigExporterV1>>,
    suggester: Option<VPtr<RigSuggesterV1>>,
    shutdown: FnPluginShutdown,
    host: Box<RigHostCell>,
    // Must drop after `shutdown` has been called (see Drop).
    lib: Option<libloading::Library>,
}

/// The host table handed to the plugin; boxed so its address is stable.
struct RigHostCell(RigHost);
// SAFETY: the table holds only `extern "C"` function pointers.
unsafe impl Send for RigHostCell {}
// SAFETY: as above; it is never mutated after creation.
unsafe impl Sync for RigHostCell {}

impl Drop for NativeAdapter {
    fn drop(&mut self) {
        services::shield((), || (self.shutdown)());
        drop(self.lib.take());
    }
}

fn path_c(p: &Path) -> Result<CString, Failure> {
    CString::new(display_path(p).to_string_lossy().into_owned()).map_err(|_| {
        let mut report = bw_core::FidelityReport::new("io", "host");
        report.error("PATH_INVALID", "path contains NUL");
        Failure::Plugin { code: RIG_ERR_INVALID, report }
    })
}

fn op_ctx(ctx: OpContext) -> OpCtx {
    OpCtx {
        granted: ctx.granted,
        read_roots: ctx.read_roots,
        write_roots: ctx.write_roots,
        cancel: ctx.cancel,
        progress: ctx.progress,
        logs: vec![],
        denied: vec![],
    }
}

impl NativeAdapter {
    /// Check the binary against the manifest (API version, id, kinds),
    /// initialise it and fetch the vtables its kinds require.
    pub(crate) fn new(manifest: &PluginManifest, fns: Fns, lib: Option<libloading::Library>) -> Result<Self, HostError> {
        let info_ptr = services::shield(std::ptr::null(), || (fns.info)());
        // SAFETY: plugin returns a pointer to static info or null.
        let info = unsafe { info_ptr.as_ref() }.ok_or_else(|| HostError::Abi(format!("{}: rig_plugin_info returned null", manifest.id)))?;
        if !api_version_supported(info.api_version) {
            return Err(HostError::Abi(format!(
                "{}: binary api_version {} is not supported (host supports {RIG_API_VERSION_MIN} to {RIG_API_VERSION})",
                manifest.id, info.api_version
            )));
        }
        if manifest.api_version.major() != Some(info.api_version) {
            return Err(HostError::Abi(format!("{}: binary api_version {} != manifest api_version {:?}", manifest.id, info.api_version, manifest.api_version)));
        }
        // SAFETY: static C string.
        let bin_id = unsafe { cstr_owned(info.plugin_id) };
        if bin_id != manifest.id {
            return Err(HostError::Abi(format!("binary id '{bin_id}' does not match manifest id '{}'", manifest.id)));
        }
        if info.kinds != manifest.kind_mask() {
            return Err(HostError::Abi(format!("{}: binary kinds {:#x} != manifest kinds {:#x}", manifest.id, info.kinds, manifest.kind_mask())));
        }
        let host = Box::new(RigHostCell(scene_api::host_table(info.api_version)));
        let host_ptr = &host.0 as *const RigHost as *mut RigHost;
        let rc = (fns.init)(host_ptr);
        if rc != RIG_OK {
            return Err(HostError::Abi(format!("{}: rig_plugin_init failed ({})", manifest.id, code_name(rc))));
        }
        // From here on, dropping the adapter calls shutdown.
        let mut this = Self { importer: None, exporter: None, suggester: None, shutdown: fns.shutdown, host, lib };
        if info.kinds & RIG_KIND_IMPORTER != 0 {
            match fns.get_importer.map(|f| f()).filter(|p| !p.is_null()) {
                Some(p) => this.importer = Some(VPtr(p)),
                None => return Err(HostError::Abi(format!("{}: declares importer but rig_get_importer returned null", manifest.id))),
            }
        }
        if info.kinds & RIG_KIND_EXPORTER != 0 {
            match fns.get_exporter.map(|f| f()).filter(|p| !p.is_null()) {
                Some(p) => this.exporter = Some(VPtr(p)),
                None => return Err(HostError::Abi(format!("{}: declares exporter but rig_get_exporter returned null", manifest.id))),
            }
        }
        // v4 only: a v1-v3 plugin listing the kind never had an entry point
        // for it, so it loads as before and the suggester is not used.
        if info.kinds & RIG_KIND_SUGGESTER != 0 && info.api_version >= RIG_API_V4 {
            match fns.get_suggester.map(|f| services::shield(std::ptr::null(), || f())).filter(|p| !p.is_null()) {
                Some(p) => this.suggester = Some(VPtr(p)),
                None => return Err(HostError::Abi(format!("{}: declares suggester but rig_get_suggester is missing or returned null", manifest.id))),
            }
        }
        Ok(this)
    }

    /// Load the native library of a spec §9.5 package.
    pub(crate) fn load(pkg: &Path, manifest: &PluginManifest) -> Result<Self, HostError> {
        let load_err = |message: String| HostError::Load { path: pkg.to_path_buf(), message };
        let lib_path = manifest::locate_library(pkg, manifest).map_err(|e| load_err(e.0))?;
        // SAFETY: loading a native plugin runs its initializers; this is
        // the trust decision documented in the crate header.
        let lib = unsafe { libloading::Library::new(&lib_path) }.map_err(|e| load_err(format!("{}: {e}", lib_path.display())))?;
        let missing = |name: &[u8], e: libloading::Error| load_err(format!("missing symbol {}: {e}", String::from_utf8_lossy(&name[..name.len() - 1])));
        // SAFETY: symbol types follow the ABI; the library stays loaded
        // for as long as the copied function pointers are used.
        let fns = unsafe {
            Fns {
                info: *lib.get::<FnPluginInfo>(SYM_PLUGIN_INFO).map_err(|e| missing(SYM_PLUGIN_INFO, e))?,
                init: *lib.get::<FnPluginInit>(SYM_PLUGIN_INIT).map_err(|e| missing(SYM_PLUGIN_INIT, e))?,
                shutdown: *lib.get::<FnPluginShutdown>(SYM_PLUGIN_SHUTDOWN).map_err(|e| missing(SYM_PLUGIN_SHUTDOWN, e))?,
                get_importer: lib.get::<FnGetImporter>(SYM_GET_IMPORTER).ok().map(|s| *s),
                get_exporter: lib.get::<FnGetExporter>(SYM_GET_EXPORTER).ok().map(|s| *s),
                // Used only when the plugin declares api_version >= 4.
                get_suggester: lib.get::<FnGetSuggester>(SYM_GET_SUGGESTER).ok().map(|s| *s),
            }
        };
        Self::new(manifest, fns, Some(lib))
    }

    fn host_ptr(&self) -> *mut RigHost {
        &self.host.0 as *const RigHost as *mut RigHost
    }
}

impl Adapter for NativeAdapter {
    fn backend(&self) -> &'static str {
        "native"
    }
    fn has_importer(&self) -> bool {
        self.importer.is_some()
    }
    fn has_exporter(&self) -> bool {
        self.exporter.is_some()
    }
    fn import_schema(&self) -> Option<String> {
        // SAFETY: plugin returns a static C string or null.
        self.importer.as_ref().map(|i| unsafe { cstr_owned((i.get().options_schema_json)()) })
    }
    fn export_schema(&self) -> Option<String> {
        // SAFETY: as above.
        self.exporter.as_ref().map(|x| unsafe { cstr_owned((x.get().options_schema_json)()) })
    }

    fn can_read(&self, head: &[u8], ext: &str) -> bool {
        let Some(imp) = &self.importer else { return false };
        let ext_c = c_string(ext);
        services::shield(0, || (imp.get().can_read)(head.as_ptr(), head.len(), ext_c.as_ptr())) > 0
    }

    fn probe(&self, path: &Path, head: &[u8]) -> u32 {
        let Some(imp) = &self.importer else { return 0 };
        let Ok(pc) = path_c(path) else { return 0 };
        services::shield(0, || (imp.get().probe)(pc.as_ptr(), head.as_ptr(), head.len())).clamp(0, 100) as u32
    }

    fn import(&self, call: ImportCall<'_>) -> Result<Done<IrScene>, Failure> {
        let Some(imp) = &self.importer else { return Err(Failure::Plugin { code: RIG_ERR_UNSUPPORTED, report: call.report }) };
        let opts_c = c_string(call.options_json);
        let ropts = RigImportOptions { options_json: opts_c.as_ptr() };
        let pc = path_c(call.path)?;
        let cancel = call.ctx.cancel.clone();
        let mut hs = HostScene::new(IrScene::default(), true, call.report);
        let scope = OpScope::begin(op_ctx(call.ctx));
        let rc = (imp.get().read)(self.host_ptr(), pc.as_ptr(), &ropts, hs.as_raw());
        let (logs, denied) = scope.finish();
        let mut report = std::mem::take(&mut hs.report);
        absorb_logs(&mut report, &logs, &denied);
        if rc == RIG_ERR_CANCELLED || cancel.load(Ordering::Relaxed) {
            return Err(Failure::Cancelled);
        }
        if rc < 0 {
            return Err(Failure::Plugin { code: rc, report });
        }
        if hs.quats_normalized > 0 {
            report.converted("QUAT_NORMALIZED", format!("{} non-unit quaternions normalized", hs.quats_normalized));
        }
        if hs.unknown_roles > 0 {
            report.warning("BONE_ROLE_UNKNOWN", format!("{} bones had unknown role codes; set to 'free'", hs.unknown_roles));
        }
        Ok(Done { value: std::mem::take(&mut hs.scene), report, logs })
    }

    fn export(&self, scene: &IrScene, call: ExportCall<'_>) -> Result<Done<()>, Failure> {
        let Some(exp) = &self.exporter else { return Err(Failure::Plugin { code: RIG_ERR_UNSUPPORTED, report: call.report }) };
        let opts_c = c_string(call.options_json);
        let xopts = RigExportOptions { options_json: opts_c.as_ptr() };
        let pc = path_c(call.path)?;
        let cancel = call.ctx.cancel.clone();
        let mut hr = HostReport::new(call.report);
        let mut hs = HostScene::new(scene.clone(), false, bw_core::FidelityReport::new(hr.report.operation.clone(), hr.report.adapter.clone()));
        let scope = OpScope::begin(op_ctx(call.ctx));
        let rc = (exp.get().validate)(self.host_ptr(), hs.as_raw(), hr.as_raw());
        let mut report = std::mem::take(&mut hr.report);
        if rc < 0 {
            let (logs, denied) = scope.finish();
            report.entries.append(&mut hs.report.entries);
            absorb_logs(&mut report, &logs, &denied);
            return Err(Failure::Plugin { code: rc, report });
        }
        if report.has_errors() && !call.force {
            let (logs, denied) = scope.finish();
            absorb_logs(&mut report, &logs, &denied);
            return Err(Failure::Blocked { report });
        }
        let rc = (exp.get().write)(self.host_ptr(), hs.as_raw(), pc.as_ptr(), &xopts);
        let (logs, denied) = scope.finish();
        report.entries.append(&mut hs.report.entries);
        absorb_logs(&mut report, &logs, &denied);
        if rc == RIG_ERR_CANCELLED || cancel.load(Ordering::Relaxed) {
            return Err(Failure::Cancelled);
        }
        if rc < 0 {
            return Err(Failure::Plugin { code: rc, report });
        }
        Ok(Done { value: (), report, logs })
    }

    fn has_suggester(&self) -> bool {
        self.suggester.is_some()
    }
    fn suggest_schema(&self) -> Option<String> {
        // SAFETY: plugin returns a static C string or null.
        self.suggester.as_ref().map(|s| unsafe { cstr_owned((s.get().options_schema_json)()) })
    }

    fn suggest(&self, scene: &IrScene, call: SuggestCall<'_>) -> Result<Done<String>, Failure> {
        let Some(sug) = &self.suggester else { return Err(Failure::Plugin { code: RIG_ERR_UNSUPPORTED, report: call.report }) };
        let opts_c = c_string(call.options_json);
        let cancel = call.ctx.cancel.clone();
        // Read-only scene; `scene_report` entries land in `hs.report`.
        let mut hs = HostScene::new(scene.clone(), false, call.report);
        let scope = OpScope::begin(op_ctx(call.ctx));
        let mut out: *const std::ffi::c_char = std::ptr::null();
        let rc = (sug.get().suggest)(self.host_ptr(), hs.as_raw(), call.mesh, opts_c.as_ptr(), &mut out);
        // Copy at once: the string is plugin memory, valid only until the
        // next call into the plugin (ABI v4 ownership rule).
        let text = (rc == RIG_OK && !out.is_null()).then(|| {
            // SAFETY: NUL-terminated plugin string, valid until the next plugin call.
            unsafe { std::ffi::CStr::from_ptr(out) }.to_str().map(str::to_owned)
        });
        let (logs, denied) = scope.finish();
        let mut report = std::mem::take(&mut hs.report);
        absorb_logs(&mut report, &logs, &denied);
        if rc == RIG_ERR_CANCELLED || cancel.load(Ordering::Relaxed) {
            return Err(Failure::Cancelled);
        }
        if rc < 0 {
            return Err(Failure::Plugin { code: rc, report });
        }
        match text {
            Some(Ok(json)) => Ok(Done { value: json, report, logs }),
            Some(Err(_)) => {
                report.error("SUGGESTION_NOT_UTF8", "the suggester returned text that is not UTF-8");
                Err(Failure::Plugin { code: RIG_ERR_FORMAT, report })
            }
            None => {
                report.error("SUGGESTION_MISSING", "the suggester returned RIG_OK without a suggestion");
                Err(Failure::Plugin { code: RIG_ERR_INVALID, report })
            }
        }
    }
}

/// The default loader: a native library in `bin/<platform>/`.
pub(crate) struct NativeLoader;

impl PackageLoader for NativeLoader {
    fn name(&self) -> &'static str {
        "native"
    }
    fn accepts(&self, pkg: &Path, _manifest: &PluginManifest) -> bool {
        pkg.join("bin").join(manifest::platform_dir()).is_dir()
    }
    fn load(&self, pkg: &Path, manifest: &PluginManifest) -> Result<Box<dyn Adapter>, HostError> {
        Ok(Box::new(NativeAdapter::load(pkg, manifest)?))
    }
}
