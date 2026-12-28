# ADR-0076: Opening a folder, and textures from nearby folders

Status: ACCEPTED (2026-12-27). Asked for by the owner ("many of my models come with textures in a separate folder, and dropping the entire folder like you can in Blender does not work"). It extends ADR-0070 (`.zip` model archives) to folders on disk, with the same model rule and the same image matching.

## Context

- Downloads are often unpacked already: `X/source/model.fbx` and `X/textures/*.png` (Sketchfab), `model.obj` with `maps/`, an FBX that names `C:\Users\artist\...\skin.png`. Each importer looks only next to the model (on purpose: a downloaded file must not make Bonewrite read arbitrary paths such as `../../secret`). So the textures arrive as images without pixels (`FBX_IMAGE_MISSING` and the like).
- Studio sent a dropped folder to the importers, which have none for folders: "No importer for ...".
- ADR-0070 already solves the same problem for a `.zip`: it ranks the model files ([`archive::rank`]), lets the user pick one when there are several, and gives images without pixels the bytes of an archive image with the same file name.

## Decision

New module `bw_builtins::folder`.

### Opening a folder

- `folder::list(reg, dir)` walks the folder (sorted, at most 8 folders deep and 20,000 entries) and returns an `archive::Listing`: the model files a registered importer reads, ranked by the ADR-0070 rule; hidden and system entries, symbolic links and junctions (never followed, so nothing outside the folder is read) and names that are not UTF-8 are skipped and listed. Archives inside the folder are not opened.
- `folder::import_folder(reg, dir, entry, importer, options)` imports the chosen model (the caller's, else the rule's first) through the ordinary importer, then fills images without pixels from every image in the walk by file name, ignoring case: first one in the model's own folder or below it, then the shallowest, then by path. The report starts with `FOLDER_MODEL_IMPORTED`, `FOLDER_OTHER_MODELS`, `FOLDER_SKIPPED` and `FOLDER_LIMIT` (the walk stopped at a limit).
- Studio: drop a folder, or **File â†’ Open folderâ€¦**; more than one model shows the archive picker (titled for a folder). `batch::import_one` also sends a folder there (for library callers).
- The CLI is unchanged: there `--import <folder>` already means a batch of every model file in it (ADR-0069). Each batch file is read through `batch::import_one`, so it gets the nearby-texture search below.

### Textures from nearby folders, when a model file is opened

- After an ordinary import of a model file (not a project, not from inside a `.zip`, not from `import_folder`), if images are still without pixels, they are looked for by file name, ignoring case, in:
  1. the model's folder and its subfolders, up to 3 deep;
  2. texture-like folders beside the model's folder (`textures`, `texture`, `tex`, `maps`, `images`, `materials`, any case) and their subfolders, up to 3 deep. This covers `X/source/model.fbx` + `X/textures/`.
  The first root that has the name wins, then the shallowest, then the path. Together the walks visit at most 5,000 entries, so a model saved straight into a large Downloads folder does not scan the disk.
- Only the folders the user's model sits in, or beside it under a texture-folder name, are read; links are not followed; only files with an image extension (the ADR-0070 list) are read, each at most 256 MiB and 1 GiB in total.
- Report: `TEXTURES_FOUND_NEARBY` (Converted, Low; the image names and the paths they came from, relative to the model's folder) and `TEXTURE_UNREADABLE` (Dropped, Medium). The importer's own missing-image entries stay above them, as with ADR-0070's `ZIP_IMAGES_FROM_ARCHIVE`.

### Rejected

- Letting each importer search wider: every format would repeat it, and a plugin's importer would read outside the model's folder without the host knowing.
- Searching the whole drive, or a user-wide texture path: slow and surprising. The manual texture tools (phase 3c of the plan, a later ADR amendment) cover the rest.

## Verification

`crates/builtins/src/folder_tests.rs`: the Sketchfab layout on disk (FBX in `source/`, its PNG in `../textures`) opened as a file and as a folder gets the pixels, with the report entries; the folder rule picks the richest format and an entry can be chosen; a folder without models is refused with `FOLDER_NO_MODEL`; hidden files are skipped; an image in an unrelated sibling folder is not used; the entry limit stops the walk with `FOLDER_LIMIT`. `crates/app-ui/src/tests_zip_import.rs`: dropping a folder with one model opens it; with two, the picker opens and opens the choice; an empty folder opens nothing and says why.

Smoke (read-only, owner downloads, CLI `--import <source/model.fbx>`): Ducati Monster 1 of 1 missing textures found in `../textures`; Luna Moth 5 of 6 (the sixth, `T_Moth_Metallic.png`, is not in the download); Celestial Fairy, Pet 03 and Monster Eye had their textures embedded already (nothing to search).

## Amendment: setting textures by hand

- **Gap.** A texture that is in neither searched place, or a model that names no texture at all, had no remedy in Studio.
- **Commands** (`bw_core::Cmd`, undoable, serialisable): `SetImage { index, image }` replaces an image, appends one (`index` = count) or removes the last one (refused with `IMAGE_IN_USE` while a material uses it; removing any other image is refused with `IMAGE_INDEX`, because it would shift the materials' references). `SetMaterial { index, material }` replaces a material (`MATERIAL_MISSING`; `MATERIAL_IMAGE_MISSING` when a texture reference names no image).
- **Inspector.** A selected mesh node lists the materials its submeshes use, each with its base colour texture ("(missing)" when it has no pixels) and **Set base colour texture…**. The file must sniff as PNG, JPEG, WebP, GIF or BMP and be at most 256 MiB. A base colour image without pixels is filled in place (every material sharing it gets it); otherwise the image is appended and the material points at it, keeping its UV set, sampler and transform. One undo step (`Cmd::Batch`).
- **File ? Find missing textures in folder…** (enabled while an image has no pixels): `folder::find_missing_in` walks the chosen folder like an opened folder and returns the filled images without changing the scene; Studio applies them as one undo step and adds a report (`TEXTURES_FOUND_NEARBY`).
- **Verification.** `bw_core` `set_image_and_material_give_a_texture_in_one_undoable_step` (in-place fill, append + point, undo exact, the validation codes, JSON round trip); `bw_builtins` `missing_textures_are_found_in_a_chosen_folder_without_changing_the_scene`; `bw_app_ui` `tests_textures.rs` (fill in place, add, two undo steps back to the original, a saved project keeps the bytes, a non-image is refused; folder fill and its undo, an empty and a missing folder; the Inspector shows both materials and two buttons).
