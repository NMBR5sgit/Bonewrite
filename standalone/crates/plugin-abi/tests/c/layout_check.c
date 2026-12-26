/* Compile-time layout check of bonewrite_plugin.h against the sizes pinned
 * in crates/plugin-abi/src/lib.rs (64-bit). Run: scripts/check_c_header.ps1 */
#include "../../include/bonewrite_plugin.h"
#include <stddef.h>
#include <stdio.h>

#define CHECK(T, N) _Static_assert(sizeof(T) == (N), #T " size drift")
CHECK(RigTrs, 80);
CHECK(RigPluginInfo, 24);
CHECK(RigNode, 104);
CHECK(RigMeshDesc, 40);
CHECK(RigMeshView, 80);
CHECK(RigMorphView, 40);
CHECK(RigSkeletonView, 16);
CHECK(RigBoneDesc, 200);
CHECK(RigSkinDesc, 56);
CHECK(RigMaterialDesc, 32);
CHECK(RigImporterV1, 32);
CHECK(RigExporterV1, 24);
/* v1 prefix (36 function pointers) is unchanged; v2 appends 12, v3 appends 2. */
_Static_assert(offsetof(RigHost, report_add) == 8 + 35 * 8, "RigHost v1 prefix drift");
_Static_assert(offsetof(RigHost, scene_add_image) == 8 + 36 * 8, "RigHost v2 start drift");
_Static_assert(offsetof(RigHost, scene_get_anim_channel) == 8 + 47 * 8, "RigHost v2 end drift");
_Static_assert(offsetof(RigHost, scene_get_rig_json) == 8 + 48 * 8, "RigHost v3 start drift");
_Static_assert(offsetof(RigHost, scene_set_rig_json) == 8 + 49 * 8, "RigHost v3 end drift");
CHECK(RigHost, 8 + 50 * 8);
CHECK(RigImageDesc, 40);
CHECK(RigTextureDesc, 48);
CHECK(RigMaterialExt, 32);
CHECK(RigAnimChannelDesc, 56);
/* v4: RigHost unchanged; one new vtable. */
CHECK(RigSuggesterV1, 16);
_Static_assert(offsetof(RigSuggesterV1, options_schema_json) == 8, "RigSuggesterV1 drift");
_Static_assert(RIG_API_VERSION == RIG_API_V4, "RIG_API_VERSION drift");

int main(void) {
    printf("bonewrite_plugin.h layout OK (api %u, min %u)\n", RIG_API_VERSION, RIG_API_VERSION_MIN);
    return 0;
}
