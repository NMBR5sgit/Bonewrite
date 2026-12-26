/* SPDX-License-Identifier: MIT
 *
 * Bonewrite plugin C ABI — RIG_API_VERSION 4 (spec §9.7, ADR-0010, ADR-0049,
 * ADR-0053, ADR-0066). Mirrors crates/plugin-abi/src/lib.rs; layout pinned
 * by tests.
 *
 * Versions: v2 (ADR-0049) appends image, texture, material-extra and
 * animation functions to the END of RigHost; v3 (ADR-0053) appends the rig
 * data JSON channel after them (docs/RIG_DATA_JSON.md). Every earlier field
 * keeps its offset. The host loads v1 to v4 plugins and sets
 * RigHost.api_version to the version the plugin declared in RigPluginInfo.
 * Read the v2 fields only when host->api_version >= 2 and the v3 fields
 * only when it is >= 3. v1, v2 and v3 plugins are unchanged.
 * v4 (ADR-0066 slice 2) leaves RigHost as in v3 and adds the optional
 * export rig_get_suggester (RigSuggesterV1, kind RIG_KIND_SUGGESTER). The
 * host looks it up only for plugins declaring api_version >= 4 and runs
 * suggesters only out of process, in bonewrite-worker.
 *
 * Ownership: the host owns RigScene / RigReport. Plugins mutate and read
 * them only through RigHost functions. Pointers returned by host read
 * functions are valid until the plugin call that obtained them returns.
 * Memory returned by read_file must be released with RigHost.free.
 * Exceptions / panics must never cross this boundary.
 */
#ifndef BONEWRITE_PLUGIN_H
#define BONEWRITE_PLUGIN_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#if defined(_WIN32)
#  define RIG_EXPORT __declspec(dllexport)
#else
#  define RIG_EXPORT __attribute__((visibility("default")))
#endif

#define RIG_API_VERSION     4u  /* newest version this header defines */
#define RIG_API_VERSION_MIN 1u  /* oldest version the host still loads */
#define RIG_API_V1          1u
#define RIG_API_V2          2u
#define RIG_API_V3          3u
#define RIG_API_V4          4u

/* v3: value of the "schema" field of the rig data JSON */
#define RIG_DATA_SCHEMA "bonewrite.rig/1"
/* v4: value of the "schema" field a suggester returns (docs/SUGGESTION_JSON.md) */
#define RIG_SUGGESTION_SCHEMA "bonewrite.suggestion/1"

/* Plugin kinds (bitmask, spec §9.4) */
#define RIG_KIND_IMPORTER         (1u << 0)
#define RIG_KIND_EXPORTER         (1u << 1)
#define RIG_KIND_RIG_TEMPLATE     (1u << 2)
#define RIG_KIND_RIG_GENERATOR    (1u << 3)
#define RIG_KIND_SKINNING_METHOD  (1u << 4)
#define RIG_KIND_TEMPLATE_PACK    (1u << 5)
#define RIG_KIND_RETARGETER       (1u << 6)
#define RIG_KIND_VALIDATOR        (1u << 7)
#define RIG_KIND_TOOL             (1u << 8)
#define RIG_KIND_EXPORT_PRESET    (1u << 9)
#define RIG_KIND_INTEGRATION      (1u << 10)
#define RIG_KIND_SUGGESTER        (1u << 11)
#define RIG_KIND_SCRIPT           (1u << 12)

/* Return codes */
#define RIG_OK                0
#define RIG_ERR_INVALID      (-1)
#define RIG_ERR_NOT_FOUND    (-2)
#define RIG_ERR_IO           (-3)
#define RIG_ERR_PERMISSION   (-4)
#define RIG_ERR_CANCELLED    (-5)
#define RIG_ERR_FORMAT       (-6)
#define RIG_ERR_INTERNAL     (-7)
#define RIG_ERR_UNSUPPORTED  (-8)

/* Log levels */
#define RIG_LOG_DEBUG 0
#define RIG_LOG_INFO  1
#define RIG_LOG_WARN  2
#define RIG_LOG_ERROR 3

/* Report categories / severities */
#define RIG_CAT_READ          0u
#define RIG_CAT_CONVERTED     1u
#define RIG_CAT_APPROXIMATED  2u
#define RIG_CAT_DROPPED       3u
#define RIG_CAT_WARNING       4u
#define RIG_CAT_ERROR         5u
#define RIG_SEV_INFO          0u
#define RIG_SEV_LOW           1u
#define RIG_SEV_MEDIUM        2u
#define RIG_SEV_HIGH          3u

/* Vertex attribute kinds */
#define RIG_ATTR_NORMAL   1u  /* 3 floats */
#define RIG_ATTR_TANGENT  2u  /* 4 floats */
#define RIG_ATTR_UV       3u  /* 2 floats, `set` = UV set */
#define RIG_ATTR_COLOR    4u  /* 4 floats, `set` = color set */

/* v2: material texture slots */
#define RIG_TEX_BASE_COLOR          0u  /* sRGB RGBA */
#define RIG_TEX_METALLIC_ROUGHNESS  1u  /* linear, G = roughness, B = metallic */
#define RIG_TEX_NORMAL              2u  /* tangent space */
#define RIG_TEX_OCCLUSION           3u  /* linear, R */
#define RIG_TEX_EMISSIVE            4u  /* sRGB RGB */
#define RIG_TEX_SLOT_COUNT          5u

/* v2: sampler codes */
#define RIG_WRAP_REPEAT           0u
#define RIG_WRAP_CLAMP_TO_EDGE    1u
#define RIG_WRAP_MIRRORED_REPEAT  2u
#define RIG_FILTER_UNSET                   0u  /* not specified (renderers use linear) */
#define RIG_FILTER_NEAREST                 1u
#define RIG_FILTER_LINEAR                  2u
#define RIG_FILTER_NEAREST_MIPMAP_NEAREST  3u  /* minification only from here */
#define RIG_FILTER_LINEAR_MIPMAP_NEAREST   4u
#define RIG_FILTER_NEAREST_MIPMAP_LINEAR   5u
#define RIG_FILTER_LINEAR_MIPMAP_LINEAR    6u

/* v2: alpha modes */
#define RIG_ALPHA_OPAQUE  0u
#define RIG_ALPHA_MASK    1u
#define RIG_ALPHA_BLEND   2u

/* v2: animation channels */
#define RIG_ANIM_TARGET_BONE   0u  /* target = skeleton handle, bone = bone index */
#define RIG_ANIM_TARGET_NODE   1u  /* target = node handle */
#define RIG_ANIM_TARGET_MORPH  2u  /* target = mesh handle; path must be WEIGHTS */
#define RIG_ANIM_PATH_TRANSLATION  0u  /* 3 floats */
#define RIG_ANIM_PATH_ROTATION     1u  /* quaternion x y z w */
#define RIG_ANIM_PATH_SCALE        2u  /* 3 floats */
#define RIG_ANIM_PATH_WEIGHTS      3u  /* one per morph target */
#define RIG_INTERP_STEP          0u
#define RIG_INTERP_LINEAR        1u
#define RIG_INTERP_CUBIC_SPLINE  2u  /* in-tangent, value, out-tangent per key */

typedef struct RigScene  RigScene;   /* opaque, host-owned */
typedef struct RigReport RigReport;  /* opaque, host-owned */

/* All transforms in UISG: right-handed, Y-up, metres. */
typedef struct RigTrs {
    double t[3];
    double r[4];   /* quaternion x, y, z, w */
    double s[3];
} RigTrs;

typedef struct RigPluginInfo {
    uint32_t    api_version;
    const char *plugin_id;
    uint32_t    kinds;
} RigPluginInfo;

typedef struct RigImportOptions { const char *options_json; } RigImportOptions;
typedef struct RigExportOptions { const char *options_json; } RigExportOptions;

typedef struct RigNode {
    const char *name;
    int32_t     parent;    /* node handle or -1 */
    RigTrs      local;
    int32_t     mesh;      /* mesh handle or -1 */
    int32_t     skeleton;  /* skeleton handle or -1 */
} RigNode;

typedef struct RigMeshDesc {
    const char     *name;
    const float    *positions;     /* xyz * vertex_count */
    size_t          vertex_count;
    const uint32_t *indices;       /* triangle list */
    size_t          index_count;
} RigMeshDesc;

typedef struct RigMeshView {
    const char     *name;
    const float    *positions;
    size_t          vertex_count;
    const uint32_t *indices;
    size_t          index_count;
    size_t          submesh_count;
    size_t          morph_count;
    size_t          uv_set_count;
    size_t          color_set_count;
    int32_t         skin_skeleton; /* skeleton handle or -1 */
} RigMeshView;

typedef struct RigMorphView {
    const char  *name;
    const float *position_deltas;
    const float *normal_deltas;    /* may be NULL */
    size_t       vertex_count;
    float        default_weight;
} RigMorphView;

typedef struct RigSkeletonView {
    const char *name;
    size_t      bone_count;
} RigSkeletonView;

typedef struct RigBoneDesc {
    uint32_t    id;            /* stable, unique within skeleton */
    int32_t     parent_index;  /* < own index, or -1 */
    const char *name;
    RigTrs      rest_local;
    RigTrs      bind_local;
    double      length;
    double      roll;
    uint32_t    deform;
    uint32_t    role;
} RigBoneDesc;

typedef struct RigSkinDesc {
    const uint32_t *counts;        /* influences per vertex */
    size_t          vertex_count;
    const uint32_t *bones;         /* flattened, `total` entries */
    const float    *weights;       /* flattened, `total` entries */
    size_t          total;
    const double   *inverse_bind_matrices; /* column-major 16 * ibm_count */
    size_t          ibm_count;
} RigSkinDesc;

typedef struct RigMaterialDesc {
    const char *name;
    float       base_color[4];
    float       metallic;
    float       roughness;
} RigMaterialDesc;

/* v2: an encoded image (PNG, JPEG, ...); the host never decodes it. */
typedef struct RigImageDesc {
    const char    *name;
    const char    *mime_type;  /* e.g. "image/png"; NULL or "" = unknown (host sniffs) */
    const uint8_t *data;       /* encoded bytes; empty only if the source image was missing */
    size_t         data_len;
    const char    *uri;        /* source path / URI, informational, may be NULL */
} RigImageDesc;

/* v2: a material's use of an image. */
typedef struct RigTextureDesc {
    int32_t  image;          /* image handle */
    uint32_t uv_set;         /* mesh UV set */
    uint32_t wrap_u;         /* RIG_WRAP_* */
    uint32_t wrap_v;
    uint32_t mag_filter;     /* RIG_FILTER_UNSET / _NEAREST / _LINEAR */
    uint32_t min_filter;     /* RIG_FILTER_* */
    uint32_t has_transform;  /* non-zero: the UV transform applies (KHR_texture_transform) */
    float    offset[2];
    float    rotation;       /* radians, counter-clockwise */
    float    scale[2];
} RigTextureDesc;

/* v2: material fields beyond RigMaterialDesc (glTF defaults: 0, 1, 1, OPAQUE, 0.5, 0). */
typedef struct RigMaterialExt {
    float    emissive_factor[3]; /* linear RGB */
    float    normal_scale;
    float    occlusion_strength;
    uint32_t alpha_mode;         /* RIG_ALPHA_* */
    float    alpha_cutoff;
    uint32_t double_sided;
} RigMaterialExt;

/* v2: one keyed property of a bone, node or mesh. Absolute local values in UISG. */
typedef struct RigAnimChannelDesc {
    uint32_t     target_kind;    /* RIG_ANIM_TARGET_* */
    int32_t      target;         /* skeleton, node or mesh handle */
    int32_t      bone;           /* bone index (bone targets), else -1 */
    uint32_t     path;           /* RIG_ANIM_PATH_* */
    uint32_t     interpolation;  /* RIG_INTERP_* */
    uint32_t     reserved;       /* must be 0 */
    const float *times;          /* seconds, strictly increasing */
    size_t       key_count;
    const float *values;         /* key_count * (3 if cubic else 1) * width, key-major */
    size_t       value_count;
} RigAnimChannelDesc;

typedef void (*RigProgressFn)(float fraction, const char *message);

typedef struct RigHost {
    uint32_t api_version;
    void   (*log)(int32_t level, const char *message);
    void  *(*alloc)(size_t size);
    void   (*free)(void *ptr);
    int32_t (*is_cancelled)(void);
    RigProgressFn progress;
    int32_t (*read_file)(const char *path, uint8_t **out_data, size_t *out_len);
    int32_t (*write_file)(const char *path, const uint8_t *data, size_t len);

    /* scene write — return handle (>= 0) or RIG_ERR_* */
    int32_t (*scene_set_metadata)(RigScene *s, const char *key, const char *value_json);
    int32_t (*scene_add_node)(RigScene *s, const RigNode *node);
    int32_t (*scene_add_mesh)(RigScene *s, const RigMeshDesc *mesh);
    int32_t (*scene_set_vertex_attr)(RigScene *s, int32_t mesh, uint32_t kind, uint32_t set,
                                     const float *data, size_t vertex_count);
    int32_t (*scene_add_submesh)(RigScene *s, int32_t mesh, uint32_t start, uint32_t count, int32_t material);
    int32_t (*scene_add_morph_target)(RigScene *s, int32_t mesh, const char *name,
                                      const float *position_deltas, const float *normal_deltas,
                                      size_t vertex_count, float default_weight);
    int32_t (*scene_add_skeleton)(RigScene *s, const char *name);
    int32_t (*scene_add_bone)(RigScene *s, int32_t skeleton, const RigBoneDesc *bone);
    int32_t (*scene_set_skin_weights)(RigScene *s, int32_t mesh, int32_t skeleton, const RigSkinDesc *skin);
    int32_t (*scene_add_material)(RigScene *s, const RigMaterialDesc *material);
    int32_t (*scene_set_extension)(RigScene *s, const char *key, const char *json);
    void    (*scene_report)(RigScene *s, uint32_t category, uint32_t severity,
                            const char *code, const char *message);

    /* scene read */
    size_t  (*scene_node_count)(const RigScene *s);
    int32_t (*scene_get_node)(const RigScene *s, size_t index, RigNode *out);
    size_t  (*scene_mesh_count)(const RigScene *s);
    int32_t (*scene_get_mesh)(const RigScene *s, size_t index, RigMeshView *out);
    int32_t (*scene_get_vertex_attr)(const RigScene *s, size_t mesh, uint32_t kind, uint32_t set,
                                     const float **out_data, size_t *out_vertex_count);
    int32_t (*scene_get_submesh)(const RigScene *s, size_t mesh, size_t index,
                                 uint32_t *start, uint32_t *count, int32_t *material);
    int32_t (*scene_get_morph)(const RigScene *s, size_t mesh, size_t index, RigMorphView *out);
    size_t  (*scene_skeleton_count)(const RigScene *s);
    int32_t (*scene_get_skeleton)(const RigScene *s, size_t index, RigSkeletonView *out);
    int32_t (*scene_get_bone)(const RigScene *s, size_t skeleton, size_t index, RigBoneDesc *out);
    int32_t (*scene_get_skin)(const RigScene *s, size_t mesh, RigSkinDesc *out);
    size_t  (*scene_material_count)(const RigScene *s);
    int32_t (*scene_get_material)(const RigScene *s, size_t index, RigMaterialDesc *out);
    size_t  (*scene_extension_count)(const RigScene *s);
    int32_t (*scene_get_extension)(const RigScene *s, size_t index, const char **out_key, const char **out_json);
    int32_t (*scene_get_metadata)(const RigScene *s, const char *key, const char **out_json);

    /* export pre-flight */
    void    (*report_add)(RigReport *r, uint32_t category, uint32_t severity,
                          const char *code, const char *message);

    /* v2 - read only when api_version >= 2 */
    int32_t (*scene_add_image)(RigScene *s, const RigImageDesc *image);
    int32_t (*scene_set_material_texture)(RigScene *s, int32_t material, uint32_t slot, const RigTextureDesc *texture);
    int32_t (*scene_set_material_ext)(RigScene *s, int32_t material, const RigMaterialExt *ext);
    int32_t (*scene_add_animation)(RigScene *s, const char *name);
    int32_t (*scene_add_anim_channel)(RigScene *s, int32_t clip, const RigAnimChannelDesc *channel);
    size_t  (*scene_image_count)(const RigScene *s);
    int32_t (*scene_get_image)(const RigScene *s, size_t index, RigImageDesc *out);
    int32_t (*scene_get_material_texture)(const RigScene *s, size_t material, uint32_t slot,
                                          RigTextureDesc *out); /* RIG_ERR_NOT_FOUND = empty slot */
    int32_t (*scene_get_material_ext)(const RigScene *s, size_t material, RigMaterialExt *out);
    size_t  (*scene_animation_count)(const RigScene *s);
    int32_t (*scene_get_animation)(const RigScene *s, size_t index, const char **out_name, size_t *out_channel_count);
    int32_t (*scene_get_anim_channel)(const RigScene *s, size_t clip, size_t index, RigAnimChannelDesc *out);

    /* v3 - read only when api_version >= 3: rig data JSON (docs/RIG_DATA_JSON.md) */
    /* *out_json is host memory, valid until the current plugin call returns. */
    int32_t (*scene_get_rig_json)(const RigScene *s, const char **out_json);
    /* Merge into an import scene. Valid parts are applied; each rejected part
     * gets a report entry and the call returns RIG_ERR_INVALID. */
    int32_t (*scene_set_rig_json)(RigScene *s, const char *json);
} RigHost;

typedef struct RigImporterV1 {
    int32_t (*can_read)(const uint8_t *head, size_t head_len, const char *ext);
    int32_t (*probe)(const char *path, const uint8_t *head, size_t head_len); /* 0..100 confidence */
    int32_t (*read)(RigHost *h, const char *path, const RigImportOptions *opt, RigScene *out_scene);
    const char *(*options_schema_json)(void);
} RigImporterV1;

typedef struct RigExporterV1 {
    int32_t (*validate)(RigHost *h, const RigScene *scene, RigReport *out_report);
    int32_t (*write)(RigHost *h, const RigScene *scene, const char *path, const RigExportOptions *opt);
    const char *(*options_schema_json)(void);
} RigExporterV1;

/* v4: a skeleton suggester (RIG_KIND_SUGGESTER). `mesh` is the ABI mesh
 * handle (index for scene_get_mesh). On RIG_OK, *out_suggestion_json is one
 * UTF-8 NUL-terminated "bonewrite.suggestion/1" document whose "mesh" field
 * is that handle (or omitted). It is PLUGIN memory: valid until the next
 * call into the plugin or rig_plugin_shutdown; the host copies it at once
 * and never frees it. options_json is a JSON object checked against
 * options_schema_json, never NULL ("{}" when empty). */
typedef struct RigSuggesterV1 {
    int32_t (*suggest)(RigHost *h, const RigScene *scene, int32_t mesh,
                       const char *options_json, const char **out_suggestion_json);
    const char *(*options_schema_json)(void);
} RigSuggesterV1;

/* Required exports */
RIG_EXPORT const RigPluginInfo *rig_plugin_info(void);
RIG_EXPORT int32_t              rig_plugin_init(RigHost *host);
RIG_EXPORT void                 rig_plugin_shutdown(void);
/* Optional exports (return NULL when the kind is not provided) */
RIG_EXPORT const RigImporterV1 *rig_get_importer(void);
RIG_EXPORT const RigExporterV1 *rig_get_exporter(void);
/* v4, optional: looked up only when RigPluginInfo.api_version >= 4 */
RIG_EXPORT const RigSuggesterV1 *rig_get_suggester(void);

#ifdef __cplusplus
}
#endif

#endif /* BONEWRITE_PLUGIN_H */
