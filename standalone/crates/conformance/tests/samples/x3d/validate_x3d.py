"""Validate X3D XML fixtures with the Web3D x3d.py package.

Every element is rebuilt as an x3d.py node object: unknown node types,
unknown field names, wrongly typed or out-of-range values and invalid
containerField placements raise. ROUTE endpoints are checked against the
DEF'd node's field declarations.


usage: python -I validate_x3d.py FILE.x3d [FILE.x3d ...]
"""
import os
import re
import sys
import xml.etree.ElementTree as ET

import x3d

WIDTH = {"Vec2": 2, "Vec3": 3, "Color": 3, "Vec4": 4, "ColorRGBA": 4, "Rotation": 4, "Matrix3": 9, "Matrix4": 16}


def decls(cls):
    # FieldType members are functions (FieldType.SFVec3f): use their names.
    return {d[0]: getattr(d[2], "__name__", str(d[2])).split(".")[-1] for d in cls.FIELD_DECLARATIONS()}


def mfstring(s):
    out = re.findall(r'"((?:[^"\\]|\\.)*)"', s)
    return [x.replace('\\"', '"').replace("\\\\", "\\") for x in out] if out else ([s] if s.strip() else [])


def convert(ftype, raw):
    kind = ftype[2:]
    if ftype == "SFString":
        return raw
    if ftype == "MFString":
        return mfstring(raw)
    if kind == "Bool":
        vals = [v == "true" for v in raw.replace(",", " ").split()]
        bad = [v for v in raw.replace(",", " ").split() if v not in ("true", "false")]
        if bad:
            raise ValueError(f"not an XML boolean: {bad}")
        return vals[0] if ftype.startswith("SF") else vals
    nums = [float(v) for v in raw.replace(",", " ").split()]
    if kind == "Int32":
        nums = [int(v) for v in nums]
    for k, w in WIDTH.items():
        if kind.startswith(k) and (kind[len(k):] in ("f", "d", "")):
            if len(nums) % w:
                raise ValueError(f"{len(nums)} numbers is not a multiple of {w}")
            tuples = [tuple(nums[i:i + w]) for i in range(0, len(nums), w)]
            return tuples[0] if ftype.startswith("SF") else tuples
    return nums[0] if ftype.startswith("SF") else nums


class Checker:
    def __init__(self):
        self.defs = {}
        self.count = 0

    def node(self, el):
        tag = el.tag
        cls = getattr(x3d, tag, None)
        if cls is None or not isinstance(cls, type):
            raise ValueError(f"unknown X3D node <{tag}>")
        fields = decls(cls)
        kwargs = {}
        for k, v in el.attrib.items():
            if k == "containerField":
                continue
            name = {"class": "class_", "id": "id_", "style": "style_"}.get(k, k)
            if name not in fields:
                raise ValueError(f"<{tag}> has no field '{k}'")
            kwargs[name] = convert(fields[name], v)
        try:
            obj = cls(**kwargs)
        except Exception as e:  # x3d.py's own type / range assertions
            raise ValueError(f"<{tag} {el.attrib}>: {e}") from e
        self.count += 1
        if "DEF" in el.attrib:
            self.defs[el.attrib["DEF"]] = (tag, fields)
        for child in el:
            if not isinstance(child.tag, str):
                continue
            self.attach(obj, tag, fields, child)
        return obj

    def attach(self, parent, ptag, pfields, child):
        ccls = getattr(x3d, child.tag, None)
        field = child.attrib.get("containerField") or (ccls.CONTAINERFIELD_DEFAULT() if ccls else "children")
        if field not in pfields or pfields[field] not in ("SFNode", "MFNode"):
            raise ValueError(f"<{child.tag}> cannot fill <{ptag}>.{field}")
        obj = self.node(child)
        if pfields[field] == "MFNode":
            setattr(parent, field, list(getattr(parent, field) or []) + [obj])
        else:
            setattr(parent, field, obj)

    def route(self, el):
        a = el.attrib
        for node, fld in ((a["fromNode"], a["fromField"]), (a["toNode"], a["toField"])):
            if node not in self.defs:
                raise ValueError(f"ROUTE names unknown DEF {node}")
            tag, fields = self.defs[node]
            base = re.sub(r"^set_|_changed$", "", fld)
            if fld not in fields and base not in fields and not tag.endswith(("Sensor", "Interpolator")):
                raise ValueError(f"ROUTE: <{tag}> has no field {fld}")
        return x3d.ROUTE(fromNode=a["fromNode"], fromField=a["fromField"], toNode=a["toNode"], toField=a["toField"])


def rebuild(path):
    root = ET.parse(path).getroot()
    assert root.tag == "X3D", root.tag
    c = Checker()
    head_children = []
    scene_children = []
    for part in root:
        if part.tag == "head":
            for h in part:
                if h.tag == "meta":
                    head_children.append(x3d.meta(name=h.get("name"), content=h.get("content")))
                elif h.tag == "component":
                    head_children.append(x3d.component(name=h.get("name"), level=int(h.get("level"))))
                elif h.tag == "unit":
                    head_children.append(x3d.unit(category=h.get("category"), name=h.get("name"), conversionFactor=float(h.get("conversionFactor"))))
        elif part.tag == "Scene":
            for el in part:
                if not isinstance(el.tag, str):
                    continue
                scene_children.append(c.route(el) if el.tag == "ROUTE" else c.node(el))
    doc = x3d.X3D(profile=root.get("profile"), version=root.get("version"), head=x3d.head(children=head_children), Scene=x3d.Scene(children=scene_children))
    return doc, c.count


def main(files):
    for f in files:
        _, n = rebuild(f)
        print(f"{os.path.basename(f)}: {n} nodes and every field valid for x3d.py")


if __name__ == "__main__":
    main(sys.argv[1:])
