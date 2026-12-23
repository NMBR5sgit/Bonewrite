/* Compile-time layout check of bonewrite_plugin.h against the sizes pinned
 * in crates/plugin-abi/src/lib.rs (64-bit). Run: scripts/check_c_header.ps1 */
#include "../../include/bonewrite_plugin.h"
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
CHECK(RigHost, 8 + 36 * 8);

int main(void) {
    printf("bonewrite_plugin.h layout OK (api %u)\n", RIG_API_VERSION);
    return 0;
}
