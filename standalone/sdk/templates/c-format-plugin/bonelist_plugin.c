/* SPDX-License-Identifier: MIT
 *
 * Template Bonewrite format plugin in C99: importer + exporter for the toy
 * `.bonelist` text format (the same format as the Rust template):
 *
 *     bonelist 1
 *     <name> <parent index or -1> tx ty tz qx qy qz qw sx sy sz length
 *
 * one bone per line, parents first, rest pose in UISG (Y-up, metres).
 * Copy this directory, change the id / extension here and in plugin.toml,
 * then replace read_scene() / write_scene(). Build: see README.md.
 *
 * Rules every plugin follows (bonewrite_plugin.h):
 *  - all file I/O goes through RigHost (read_file / write_file) so the
 *    user's capability approvals apply;
 *  - memory from read_file is released with RigHost.free;
 *  - pointers returned by host read functions are valid only during the
 *    current call;
 *  - nothing the format cannot hold is lost silently: report it.
 */
#define _CRT_SECURE_NO_WARNINGS /* MSVC: sscanf/vsnprintf are used safely */
#include "bonewrite_plugin.h"

#include <math.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define PLUGIN_ID "com.example.bonelist-c"
#define MAGIC "bonelist 1"

/* Declares ABI v1: the host then reports every image, texture and animation
 * clip this exporter cannot write. A v2 plugin (RIG_API_V2) gets those through
 * the v2 RigHost functions and must report what it drops itself. */
static const RigPluginInfo INFO = {RIG_API_V1, PLUGIN_ID, RIG_KIND_IMPORTER | RIG_KIND_EXPORTER};
static const char NO_OPTIONS[] = "{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{}}";

RIG_EXPORT const RigPluginInfo *rig_plugin_info(void) { return &INFO; }
RIG_EXPORT int32_t rig_plugin_init(RigHost *host) {
    return host != NULL && host->api_version == RIG_API_V1 ? RIG_OK : RIG_ERR_UNSUPPORTED;
}
RIG_EXPORT void rig_plugin_shutdown(void) {}

/* ------------------------------------------------------------- import */

static int has_magic(const uint8_t *head, size_t n) {
    return head != NULL && n >= strlen(MAGIC) && memcmp(head, MAGIC, strlen(MAGIC)) == 0;
}
static int32_t can_read(const uint8_t *head, size_t n, const char *ext) {
    (void)ext;
    return has_magic(head, n);
}
static int32_t probe(const char *path, const uint8_t *head, size_t n) {
    (void)path;
    return has_magic(head, n) ? 100 : 0;
}
static const char *options_schema(void) { return NO_OPTIONS; }

static int32_t syntax_error(RigHost *h, RigScene *s, int line, const char *what) {
    char msg[200];
    snprintf(msg, sizeof msg, "line %d: %s", line, what);
    h->scene_report(s, RIG_CAT_ERROR, RIG_SEV_HIGH, "BONELIST_SYNTAX", msg);
    return RIG_ERR_FORMAT;
}

static int blank(const char *line) { return line[strspn(line, " \t\r")] == '\0'; }

static int32_t read_scene(RigHost *h, const char *path, const RigImportOptions *opt, RigScene *s) {
    uint8_t *data = NULL;
    size_t len = 0;
    char *text, *line, *next;
    int32_t rc, skeleton = -1;
    int lineno = 0, count = 0;
    (void)opt; /* no options: the schema is an empty object */
    if (h->is_cancelled()) return RIG_ERR_CANCELLED;
    rc = h->read_file(path, &data, &len);
    if (rc < 0) return rc;
    text = (char *)malloc(len + 1);
    if (text == NULL) {
        h->free(data);
        return RIG_ERR_INTERNAL;
    }
    if (len > 0) memcpy(text, data, len);
    text[len] = '\0';
    h->free(data);
    if (memchr(text, '\0', len) != NULL) rc = syntax_error(h, s, 1, "binary data (NUL byte)");

    for (line = text; line != NULL && rc >= 0; line = next) {
        char name[256];
        int parent, used = 0, k, ok = 1;
        double v[11];
        RigBoneDesc b;
        next = strchr(line, '\n');
        if (next != NULL) *next++ = '\0';
        lineno++;
        if (blank(line)) continue;
        if (skeleton < 0) {
            if (strncmp(line, MAGIC, strlen(MAGIC)) != 0 || !blank(line + strlen(MAGIC))) {
                rc = syntax_error(h, s, lineno, "missing 'bonelist 1' header");
            } else {
                rc = skeleton = h->scene_add_skeleton(s, "bonelist");
            }
            continue;
        }
        if (sscanf(line, " %255s %d %lf %lf %lf %lf %lf %lf %lf %lf %lf %lf %lf %n", name, &parent, &v[0], &v[1], &v[2], &v[3],
                   &v[4], &v[5], &v[6], &v[7], &v[8], &v[9], &v[10], &used) != 13 ||
            used == 0 || line[used] != '\0') {
            rc = syntax_error(h, s, lineno, "expected 13 fields");
            break;
        }
        for (k = 0; k < 11; k++) ok &= isfinite(v[k]) != 0;
        if (!ok) rc = syntax_error(h, s, lineno, "numbers must be finite");
        else if (parent < -1 || parent >= count) rc = syntax_error(h, s, lineno, "parent must be -1 or an earlier bone");
        if (rc < 0) break;
        memset(&b, 0, sizeof b);
        b.id = (uint32_t)count;
        b.parent_index = parent;
        b.name = name;
        for (k = 0; k < 3; k++) b.rest_local.t[k] = v[k];
        for (k = 0; k < 4; k++) b.rest_local.r[k] = v[3 + k];
        for (k = 0; k < 3; k++) b.rest_local.s[k] = v[7 + k];
        b.bind_local = b.rest_local;
        b.length = v[10];
        b.deform = 1;
        rc = h->scene_add_bone(s, skeleton, &b);
        count++;
    }
    free(text);
    if (rc >= 0 && count == 0) rc = syntax_error(h, s, lineno, skeleton < 0 ? "empty file" : "no bones");
    return rc < 0 ? rc : RIG_OK;
}

/* ------------------------------------------------------------- export */

static int same_trs(const RigTrs *a, const RigTrs *b) {
    int k;
    for (k = 0; k < 3; k++)
        if (a->t[k] != b->t[k] || a->s[k] != b->s[k]) return 0;
    for (k = 0; k < 4; k++)
        if (a->r[k] != b->r[k]) return 0;
    return 1;
}
static int has_space(const char *s) {
    for (; *s; s++)
        if (*s == ' ' || *s == '\t' || *s == '\r' || *s == '\n') return 1;
    return 0;
}

static int32_t validate(RigHost *h, const RigScene *s, RigReport *r) {
    RigSkeletonView sk;
    RigBoneDesc b;
    size_t i;
    int pose = 0, ids = 0;
    if (h->scene_skeleton_count(s) == 0 || h->scene_get_skeleton(s, 0, &sk) < 0 || sk.bone_count == 0) {
        h->report_add(r, RIG_CAT_ERROR, RIG_SEV_HIGH, "BONELIST_NO_SKELETON", "the scene has no skeleton with bones");
        return RIG_OK;
    }
    for (i = 0; i < sk.bone_count; i++) {
        if (h->scene_get_bone(s, 0, i, &b) < 0) continue;
        pose |= !same_trs(&b.bind_local, &b.rest_local) || b.roll != 0.0 || !b.deform || b.role != 0;
        ids |= b.id != i || b.name == NULL || b.name[0] == '\0' || has_space(b.name);
    }
    if (h->scene_mesh_count(s) + h->scene_material_count(s) + h->scene_node_count(s) + h->scene_extension_count(s) > 0)
        h->report_add(r, RIG_CAT_DROPPED, RIG_SEV_HIGH, "BONELIST_DATA_DROPPED", "not written: meshes, materials, nodes and extensions");
    if (h->scene_skeleton_count(s) > 1 || sk.name == NULL || strcmp(sk.name, "bonelist") != 0)
        h->report_add(r, RIG_CAT_DROPPED, RIG_SEV_HIGH, "BONELIST_DATA_DROPPED", "not written: extra skeletons and the skeleton name");
    if (pose)
        h->report_add(r, RIG_CAT_DROPPED, RIG_SEV_HIGH, "BONELIST_DATA_DROPPED", "not written: bind poses, roll, deform flags and roles");
    if (ids)
        h->report_add(r, RIG_CAT_DROPPED, RIG_SEV_HIGH, "BONELIST_DATA_DROPPED",
                      "not written: bone ids (renumbered) and whitespace in names ('_')");
    return RIG_OK;
}

typedef struct {
    char *p;
    size_t len, cap;
    int failed;
} Buf;

static void put(Buf *b, const char *fmt, ...) {
    va_list ap;
    int n;
    if (b->failed) return;
    va_start(ap, fmt);
    n = vsnprintf(NULL, 0, fmt, ap);
    va_end(ap);
    if (n < 0) {
        b->failed = 1;
        return;
    }
    if (b->len + (size_t)n + 1 > b->cap) {
        size_t cap = (b->cap + (size_t)n + 1) * 2;
        char *p = (char *)realloc(b->p, cap);
        if (p == NULL) {
            b->failed = 1;
            return;
        }
        b->p = p;
        b->cap = cap;
    }
    va_start(ap, fmt);
    vsnprintf(b->p + b->len, b->cap - b->len, fmt, ap);
    va_end(ap);
    b->len += (size_t)n;
}

static int32_t write_scene(RigHost *h, const RigScene *s, const char *path, const RigExportOptions *opt) {
    Buf out = {NULL, 0, 0, 0};
    RigSkeletonView sk;
    RigBoneDesc b;
    size_t i;
    int32_t rc;
    (void)opt;
    if (h->is_cancelled()) return RIG_ERR_CANCELLED;
    if (h->scene_get_skeleton(s, 0, &sk) < 0) return RIG_ERR_INVALID; /* validate() reported it */
    put(&out, "%s\n", MAGIC);
    for (i = 0; i < sk.bone_count; i++) {
        const RigTrs *t = &b.rest_local;
        char name[256];
        size_t k;
        if (h->scene_get_bone(s, 0, i, &b) < 0) return RIG_ERR_INTERNAL;
        snprintf(name, sizeof name, "%s", b.name != NULL && b.name[0] != '\0' ? b.name : "bone");
        for (k = 0; name[k]; k++)
            if (name[k] == ' ' || name[k] == '\t' || name[k] == '\r' || name[k] == '\n') name[k] = '_';
        put(&out, "%s %d %.17g %.17g %.17g %.17g %.17g %.17g %.17g %.17g %.17g %.17g %.17g\n", name, (int)b.parent_index, t->t[0],
            t->t[1], t->t[2], t->r[0], t->r[1], t->r[2], t->r[3], t->s[0], t->s[1], t->s[2], b.length);
    }
    rc = out.failed ? RIG_ERR_INTERNAL : h->write_file(path, (const uint8_t *)out.p, out.len);
    free(out.p);
    return rc < 0 ? rc : RIG_OK;
}

static const RigImporterV1 IMPORTER = {can_read, probe, read_scene, options_schema};
static const RigExporterV1 EXPORTER = {validate, write_scene, options_schema};

RIG_EXPORT const RigImporterV1 *rig_get_importer(void) { return &IMPORTER; }
RIG_EXPORT const RigExporterV1 *rig_get_exporter(void) { return &EXPORTER; }
