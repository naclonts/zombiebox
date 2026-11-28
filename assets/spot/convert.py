"""Convert the supplied Spot LOD1 into rigid meshes for the shared renderer."""

import argparse
import json
from pathlib import Path
import struct
from zipfile import ZipFile

import numpy as np


PROJECT = Path(__file__).resolve().parents[2]
SOURCE = PROJECT / "docs/npc/spot_robot_lod_pack.zip"
OUTPUT = PROJECT / "assets/spot/spot-lod1.zbsp"
SCALE = 0.14

# Node indices in the supplied LOD1. The two rear chains lie outside the Body node.
SHOULDERS = (20, 36, 105, 117)
HIPS = (22, 38, 107, 119)
KNEES = (23, 39, 108, 120)

COMPONENT_TYPES = {5121: "u1", 5123: "<u2", 5125: "<u4", 5126: "<f4"}
COMPONENT_COUNTS = {"SCALAR": 1, "VEC3": 3, "VEC4": 4}


def read_glb():
    with ZipFile(SOURCE) as archive:
        data = archive.read("spot_baked_lod1.glb")
    json_length, json_kind = struct.unpack_from("<I4s", data, 12)
    json_start = 20
    binary_header = json_start + json_length
    binary_length, binary_kind = struct.unpack_from("<I4s", data, binary_header)
    if data[:4] != b"glTF" or json_kind != b"JSON" or binary_kind != b"BIN\x00":
        raise ValueError("Expected a binary glTF with JSON and BIN chunks")
    binary_start = binary_header + 8
    return json.loads(data[json_start:binary_header]), data[binary_start:binary_start + binary_length]


def local_transform(node):
    if "matrix" in node:
        return np.array(node["matrix"]).reshape(4, 4).T
    x, y, z, w = node.get("rotation", (0, 0, 0, 1))
    rotation = np.array([
        [1 - 2 * (y*y + z*z), 2 * (x*y - z*w), 2 * (x*z + y*w)],
        [2 * (x*y + z*w), 1 - 2 * (x*x + z*z), 2 * (y*z - x*w)],
        [2 * (x*z - y*w), 2 * (y*z + x*w), 1 - 2 * (x*x + y*y)],
    ])
    transform = np.eye(4)
    transform[:3, :3] = rotation @ np.diag(node.get("scale", (1, 1, 1)))
    transform[:3, 3] = node.get("translation", (0, 0, 0))
    return transform


def read_accessor(document, data, index):
    descriptor = document["accessors"][index]
    view = document["bufferViews"][descriptor["bufferView"]]
    dtype = np.dtype(COMPONENT_TYPES[descriptor["componentType"]])
    component_count = COMPONENT_COUNTS[descriptor["type"]]
    offset = view.get("byteOffset", 0) + descriptor.get("byteOffset", 0)
    stride = view.get("byteStride", dtype.itemsize * component_count)
    values = np.ndarray(
        (descriptor["count"], component_count),
        dtype=dtype,
        buffer=data,
        offset=offset,
        strides=(stride, dtype.itemsize),
    ).copy()
    if descriptor.get("normalized"):
        values = values.astype("f4") / np.iinfo(dtype).max
    return values


def convert(document, data):
    nodes = document["nodes"]
    world_transforms = {}
    ancestors = {}

    def visit(index, parent_transform, parents):
        node = nodes[index]
        world_transforms[index] = parent_transform @ local_transform(node)
        ancestors[index] = (*parents, index)
        for child in node.get("children", ()):
            visit(child, world_transforms[index], ancestors[index])

    scene = document["scenes"][document.get("scene", 0)]
    for root in scene["nodes"]:
        visit(root, np.eye(4), ())

    # The first group is the chassis, followed by one hip and knee group per leg.
    groups = [([], []) for _ in range(9)]
    for index, node in enumerate(nodes):
        if "mesh" not in node:
            continue
        group = 0
        for leg, shoulder in enumerate(SHOULDERS):
            if shoulder in ancestors[index]:
                group = 1 + 2 * leg + (KNEES[leg] in ancestors[index])
                break

        primitive = document["meshes"][node["mesh"]]["primitives"][0]
        attributes = primitive["attributes"]
        positions = read_accessor(document, data, attributes["POSITION"])
        normals = read_accessor(document, data, attributes["NORMAL"])
        colors = read_accessor(document, data, attributes["COLOR_0"])

        transform = world_transforms[index]
        positions = (np.c_[positions, np.ones(len(positions))] @ transform.T)[:, :3]
        normals = normals @ np.linalg.inv(transform[:3, :3])
        normals /= np.linalg.norm(normals, axis=1)[:, None]
        if colors.shape[1] == 3:
            colors = np.c_[colors, np.ones(len(colors))]

        vertices, indices = groups[group]
        base_index = sum(len(mesh) for mesh in vertices)
        vertices.append(np.c_[positions, normals, colors])
        indices.append(read_accessor(document, data, primitive["indices"]).flatten() + base_index)

    all_positions = np.concatenate([np.concatenate(vertices)[:, :3] for vertices, _ in groups])
    ground = all_positions[:, 1].min()
    center = (all_positions[:, 2].min() + all_positions[:, 2].max()) / 2
    output = bytearray(b"SPOT")

    for part, (vertices, indices) in enumerate(groups):
        vertices = np.concatenate(vertices)
        indices = np.concatenate(indices)
        vertices[:, 0] *= SCALE
        vertices[:, 1] = (vertices[:, 1] - ground) * SCALE
        vertices[:, 2] = (vertices[:, 2] - center) * SCALE
        pivot = np.zeros(3)
        if part:
            joint_nodes = HIPS if part % 2 else KNEES
            x, y, z = world_transforms[joint_nodes[(part - 1) // 2]][:3, 3]
            pivot = np.array([x * SCALE, (y - ground) * SCALE, (z - center) * SCALE])
            vertices[:, :3] -= pivot

        output.extend(struct.pack("<II3f", len(vertices), len(indices), *pivot))
        output.extend(vertices.astype("<f4").tobytes())
        output.extend(indices.astype("<u4").tobytes())
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=OUTPUT)
    arguments = parser.parse_args()
    arguments.output.write_bytes(convert(*read_glb()))


if __name__ == "__main__":
    main()
