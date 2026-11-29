"""Flatten the supplied GLB's colored triangles into the renderer's zbweapon stream."""
import json
import struct
from pathlib import Path

root = Path(__file__).resolve().parent
blob = (root / 'flamethrower.glb').read_bytes()
json_size, json_type = struct.unpack_from('<II', blob, 12)
assert json_type == 0x4e4f534a
scene = json.loads(blob[20:20 + json_size])
offset = 20 + json_size
binary_size, binary_type = struct.unpack_from('<II', blob, offset)
assert binary_type == 0x004e4942
binary = blob[offset + 8:offset + 8 + binary_size]


def accessor(index):
    entry = scene['accessors'][index]
    view = scene['bufferViews'][entry['bufferView']]
    offset = view.get('byteOffset', 0) + entry.get('byteOffset', 0)
    count = {'SCALAR': 1, 'VEC3': 3, 'VEC4': 4}[entry['type']]
    kind = {5121: 'B', 5123: 'H', 5125: 'I', 5126: 'f'}[entry['componentType']]
    fmt = '<' + kind * count
    stride = view.get('byteStride', struct.calcsize(fmt))
    return [struct.unpack_from(fmt, binary, offset + i * stride) for i in range(entry['count'])]


out = bytearray()
for node in scene['nodes']:
    if 'mesh' not in node:
        continue
    assert not any(key in node for key in ('translation', 'rotation', 'scale', 'matrix'))
    for primitive in scene['meshes'][node['mesh']]['primitives']:
        assert primitive.get('mode', 4) == 4
        positions = accessor(primitive['attributes']['POSITION'])
        colors = accessor(primitive['attributes']['COLOR_0'])
        for (index,) in accessor(primitive['indices']):
            out.extend(struct.pack('<3f4B', *positions[index], *colors[index]))
(root / 'flamethrower.zbweapon').write_bytes(out)
