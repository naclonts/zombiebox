"""Convert the supplied vertex-colored V2 GLBs into Zombiebox rigid meshes.

Run with Python 3. The file format starts with ZBM1 and the node count (u8).
Each parent-first node stores a length-prefixed name, parent (u8, 255 at the
root), translation (three f32), and vertex and index counts (two u32). Vertices
store position and normal (six f32), RGB (three u8), and an unlit flag (u8).
Indices are u16. All numeric fields are little-endian.
"""

import json
from pathlib import Path
from itertools import repeat
import struct


ROOT = Path(__file__).resolve().parent
MODULES = (
    "mech_body",
    "arm_power_fist",
    "arm_gatling",
    "arm_rocket_launcher",
    "arm_flamethrower",
)
COMPONENTS = {5121: "B", 5123: "H", 5125: "I", 5126: "f"}
WIDTHS = {"SCALAR": 1, "VEC3": 3, "VEC4": 4}
IDENTITY_AXES = (1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0)


def convert(source):
    data = source.read_bytes()
    magic, version, size, json_size, json_type = struct.unpack_from("<4sIII4s", data)
    assert (magic, version, size, json_type) == (b"glTF", 2, len(data), b"JSON")
    document = json.loads(data[20:20 + json_size])
    binary_header = 20 + json_size
    binary_size, binary_type = struct.unpack_from("<I4s", data, binary_header)
    assert binary_type == b"BIN\x00" and binary_header + 8 + binary_size == len(data)

    def accessor(index):
        field = document["accessors"][index]
        view = document["bufferViews"][field["bufferView"]]
        shape = struct.Struct("<" + COMPONENTS[field["componentType"]] * WIDTHS[field["type"]])
        offset = binary_header + 8 + view.get("byteOffset", 0) + field.get("byteOffset", 0)
        stride = view.get("byteStride", shape.size)
        return (shape.unpack_from(data, offset + row * stride) for row in range(field["count"]))

    nodes = document["nodes"]
    packed_nodes = []

    def visit(node_index, parent):
        node = nodes[node_index]
        assert "rotation" not in node and "scale" not in node and "translation" not in node
        matrix = node.get("matrix", (*IDENTITY_AXES, 0, 0, 0, 1))
        assert tuple(matrix[:12]) == IDENTITY_AXES and matrix[15] == 1
        node_name = node["name"].encode("ascii")
        children = node.get("children", ())
        vertices = {}
        indices = []
        for child_index in children:
            child = nodes[child_index]
            if "mesh" not in child:
                continue
            assert not ({"matrix", "translation", "rotation", "scale", "children"} & child.keys())
            for primitive in document["meshes"][child["mesh"]]["primitives"]:
                assert primitive.get("mode", 4) == 4
                material = document["materials"][primitive["material"]]
                attrs = primitive["attributes"]
                emission = material.get("emissiveFactor")
                if emission is not None:
                    colors = repeat(tuple(round(value * 255) for value in emission))
                else:
                    color_accessor = document["accessors"][attrs["COLOR_0"]]
                    assert color_accessor["componentType"] == 5121 and color_accessor["normalized"]
                    colors = accessor(attrs["COLOR_0"])
                remap = []
                for pos, norm, color in zip(accessor(attrs["POSITION"]), accessor(attrs["NORMAL"]), colors):
                    vertex = struct.pack("<6f4B", *pos, *norm, *color[:3], emission is not None)
                    remap.append(vertices.setdefault(vertex, len(vertices)))
                indices.extend(remap[index] for (index,) in accessor(primitive["indices"]))

        index = len(packed_nodes)
        header = struct.pack("<B", len(node_name)) + node_name
        header += struct.pack("<B3f2I", parent, *matrix[12:15], len(vertices), len(indices))
        packed_nodes.append(header + b"".join(vertices) + struct.pack(f"<{len(indices)}H", *indices))
        for child_index in children:
            if "mesh" not in nodes[child_index]:
                visit(child_index, index)

    scene = document["scenes"][document.get("scene", 0)]
    (world,) = scene["nodes"]
    assert nodes[world]["name"] == "world" and "matrix" not in nodes[world]
    (root,) = nodes[world]["children"]
    visit(root, 255)
    return b"ZBM1" + bytes([len(packed_nodes)]) + b"".join(packed_nodes)


if __name__ == "__main__":
    output = ROOT / "converted"
    output.mkdir(exist_ok=True)
    for name in MODULES:
        (output / f"{name}.zbmech").write_bytes(convert(ROOT / "mobile" / f"{name}.glb"))
