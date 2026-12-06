"""Builds the stem separation model file, htdemucs_core.onnx.

Starts from the published ONNX export of htdemucs (MIT) that earlier
versions of the app downloaded, checked by its SHA-256, and keeps only the
network: the app computes the spectrum it reads and turns the spectra it
returns back into sound itself (`crates/separate/src/spectral.rs`). Without
those parts the model runs on a graphics processor: the iSTFT alone was
16,000 small operations that split the graph into hundreds of pieces.

Two more changes, both exact rewrites with the same weight values:
- a transposed convolution with kernel 8 and stride 4 becomes an ordinary
  convolution with four interleaved output phases;
- a 1-D convolution over more than 16,384 samples runs as a batch of
  overlapping blocks (Core ML refuses longer ones and leaves them on the
  processor), and a zero padding becomes a concatenation with zeros.

    mix        [1, 2, 343980]         the window, planar stereo at 44.1 kHz
    spec       [1, 4, 2048, 336]      its spectrum (left re, left im, right re, right im)
    spec_stems [1, 4, 4, 2048, 336]   the four stems' spectra, same layout
    wave_stems [1, 4, 2, 343980]      the four stems' time branch
    stems = wave_stems + iSTFT(spec_stems)

Usage (needs onnx, onnxruntime and numpy; nothing is installed in the repo):

    uv run --python 3.12 --with onnx==1.23.2 --with protobuf==7.36.2 \\
        --with onnxruntime==1.24.4 --with numpy==2.5.5 \\
        python scripts/export_stem_model.py OUT_DIR [SOURCE]

SOURCE is the published model file; without it, it is downloaded. Prints
the file's SHA-256 and size, which go in `crates/separate/src/model.rs`
(MODEL_SHA256, MODEL_SIZE).
"""

from __future__ import annotations

import hashlib
import sys
import urllib.request
from pathlib import Path

SOURCE_URL = (
    "https://huggingface.co/StemSplitio/htdemucs-onnx/resolve/"
    "main/htdemucs_fp16weights.onnx"
)
SOURCE_SHA256 = "d05c269d0178d2a72ad484b10b11dd370193fc923201c3b27a99f848745db70a"
OUT_FILE = "htdemucs_core.onnx"
# Core ML compiles the model once and keeps it under this key: change it
# with every new file.
CACHE_KEY = "htdemucscore1"
LIMIT = 16384
SEGMENT, BINS, FRAMES = 343_980, 2048, 336
RENAME = {
    "/Cast_1_output_0": "spec",
    "/Add_3_output_0": "spec_stems",
    "/Add_4_output_0": "wave_stems",
}
SHAPES = {
    "spec": [1, 4, BINS, FRAMES],
    "spec_stems": [1, 4, 4, BINS, FRAMES],
    "wave_stems": [1, 4, 2, SEGMENT],
}


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def source(path: Path | None, out_dir: Path) -> Path:
    if path is None:
        path = out_dir / "source.onnx"
        urllib.request.urlretrieve(SOURCE_URL, path)
    if sha256(path) != SOURCE_SHA256:
        sys.exit(f"{path} is not the published model (SHA-256 differs)")
    return path


def cut(model):
    """The network alone: from (mix, spec) to (spec_stems, wave_stems)."""
    from onnx import TensorProto, helper, utils

    for old, new in RENAME.items():
        model.graph.value_info.append(helper.make_tensor_value_info(old, TensorProto.FLOAT, SHAPES[new]))
    core = utils.Extractor(model).extract_model(["mix", "/Cast_1_output_0"], ["/Add_3_output_0", "/Add_4_output_0"])
    for n in core.graph.node:
        n.input[:] = [RENAME.get(i, i) for i in n.input]
        n.output[:] = [RENAME.get(o, o) for o in n.output]
    for v in list(core.graph.input) + list(core.graph.output) + list(core.graph.value_info):
        v.name = RENAME.get(v.name, v.name)
    return core


def shapes_of(model, names: list[str]) -> dict[str, tuple]:
    """Runs the model once (on silence) and returns the shapes of `names`."""
    import numpy as np
    import onnxruntime as ort
    from onnx import TensorProto, helper

    probe = type(model)()
    probe.CopyFrom(model)
    have = {o.name for o in probe.graph.output}
    probe.graph.output.extend(
        helper.make_tensor_value_info(n, TensorProto.FLOAT, None) for n in names if n not in have
    )
    so = ort.SessionOptions()
    so.intra_op_num_threads = 4
    sess = ort.InferenceSession(probe.SerializeToString(), so, providers=["CPUExecutionProvider"])
    feeds = {
        "mix": np.zeros((1, 2, SEGMENT), np.float32),
        "spec": np.zeros(SHAPES["spec"], np.float32),
    }
    return {n: o.shape for n, o in zip(names, sess.run(names, feeds))}


class Rewriter:
    """Replaces nodes by equivalent ones Core ML accepts."""

    def __init__(self, model) -> None:
        self.model = model
        self.inits = {t.name: t for t in model.graph.initializer}
        self.producer = {o: n for n in model.graph.node for o in n.output}
        self.nodes: list = []
        self.new_inits: list = []
        self.count = 0

    def name(self, base: str) -> str:
        self.count += 1
        return f"{base}/core_{self.count}"

    def array(self, name: str):
        """The values behind a weight, and whether they are stored in fp16."""
        from onnx import numpy_helper

        if name in self.inits:
            return numpy_helper.to_array(self.inits[name]), False
        cast = self.producer[name]
        assert cast.op_type == "Cast", cast.name
        return numpy_helper.to_array(self.inits[cast.input[0]]), True

    def const(self, base: str, values, fp16: bool = False) -> str:
        import numpy as np
        from onnx import TensorProto, helper, numpy_helper

        out = self.name(base)
        if fp16:
            self.new_inits.append(numpy_helper.from_array(values.astype(np.float16), out + "__fp16"))
            self.nodes.append(helper.make_node("Cast", [out + "__fp16"], [out], to=TensorProto.FLOAT, name=out + "_Cast"))
        else:
            self.new_inits.append(numpy_helper.from_array(values, out))
        return out

    def ints(self, base: str, *values: int) -> str:
        import numpy as np

        return self.const(base, np.array(values, np.int64))

    def node(self, op: str, inputs: list[str], base: str, out: str | None = None, **attrs) -> str:
        from onnx import helper

        out = out or self.name(base)
        self.nodes.append(helper.make_node(op, inputs, [out], name=self.name(base) + "_" + op, **attrs))
        return out

    def zeros_after(self, base: str, x: str, shape: tuple, extra: int, out: str | None = None) -> str:
        import numpy as np

        z = self.const(base, np.zeros((*shape[:-1], extra), np.float32))
        return self.node("Concat", [x, z], base, out, axis=len(shape) - 1)

    def blocked_conv(self, base, x, shape, w, b, k, stride, dil, pads, out) -> None:
        """Conv1d over a long input as a batch of overlapping blocks."""
        import numpy as np

        _, c, length = shape
        lp = length + pads[0] + pads[1]
        span = dil * (k - 1) + 1
        lo = (lp - span) // stride + 1
        blocks = -(-lo // ((LIMIT - span) // stride + 1))
        n = -(-lo // blocks)
        bl = (n - 1) * stride + span
        right = pads[1] + max(0, (blocks - 1) * n * stride + bl - lp)
        parts = [x]
        if pads[0]:
            parts.insert(0, self.const(base, np.zeros((1, c, pads[0]), np.float32)))
        if right:
            parts.append(self.const(base, np.zeros((1, c, right), np.float32)))
        xp = self.node("Concat", parts, base, axis=2)
        starts = [i * n * stride for i in range(blocks)]
        chunks = [self.node("Slice", [xp, self.ints(base, s), self.ints(base, s + bl), self.ints(base, 2)], base) for s in starts]
        xb = self.node("Concat", chunks, base, axis=0)
        yb = self.node("Conv", [xb, w] + ([b] if b else []), base, kernel_shape=[k], strides=[stride], dilations=[dil], pads=[0, 0], group=1)
        yt = self.node("Transpose", [yb], base, perm=[1, 0, 2])
        yr = self.node("Reshape", [yt, self.ints(base, 1, -1, blocks * n)], base)
        self.node("Slice", [yr, self.ints(base, 0), self.ints(base, lo), self.ints(base, 2)], base, out)

    def phased_conv_transpose(self, base, x, shape, w_name, b_name, out) -> None:
        """ConvTranspose1d (kernel 8, stride 4) as a kernel-2 Conv1d with four
        output phases, interleaved: y[4t + r] = x[t-1] w[4+r] + x[t] w[r]."""
        import numpy as np

        w, fp16 = self.array(w_name)  # [C, Co, 8]
        c, co, _ = w.shape
        kw = np.empty((co, 4, c, 2), w.dtype)
        for r in range(4):
            kw[:, r, :, 0] = w[:, :, 4 + r].T
            kw[:, r, :, 1] = w[:, :, r].T
        kernel = self.const(base, kw.reshape(co * 4, c, 2), fp16)
        bias = None
        if b_name:
            b, bfp16 = self.array(b_name)
            bias = self.const(base, np.repeat(b, 4), bfp16)
        t = shape[-1] + 1
        phases = self.name(base)
        if shape[-1] + 2 > LIMIT:
            self.blocked_conv(base, x, shape, kernel, bias, 2, 1, 1, [1, 1], phases)
        else:
            self.node("Conv", [x, kernel] + ([bias] if bias else []), base, phases, kernel_shape=[2], pads=[1, 1])
        r4 = self.node("Reshape", [phases, self.ints(base, 1, co, 4, t)], base)
        tr = self.node("Transpose", [r4], base, perm=[0, 1, 3, 2])
        self.node("Reshape", [tr, self.ints(base, 1, co, 4 * t)], base, out)


def attrs(n) -> dict:
    from onnx import helper

    return {a.name: helper.get_attribute_value(a) for a in n.attribute}


def rewrite(model):
    g = model.graph
    targets = [
        n for n in g.node
        if (n.op_type in ("Conv", "ConvTranspose") and len(attrs(n).get("kernel_shape", [])) == 1)
        or (n.op_type == "Pad" and attrs(n).get("mode", b"constant") == b"constant")
    ]
    shapes = shapes_of(model, sorted({n.input[0] for n in targets} | {n.output[0] for n in targets}))
    rw = Rewriter(model)
    dropped = set()
    for n in targets:
        a = attrs(n)
        base = n.name.rsplit("/", 1)[0]
        x, y = n.input[0], n.output[0]
        xs, ys = shapes[x], shapes[y]
        if n.op_type == "Pad":
            assert xs[:-1] == ys[:-1] and ys[-1] >= xs[-1], n.name
            assert len(n.input) < 3 or not n.input[2], n.name
            rw.zeros_after(base, x, xs, ys[-1] - xs[-1], y)
        elif n.op_type == "ConvTranspose":
            if max(xs[-1], ys[-1]) <= LIMIT:
                continue
            assert a["kernel_shape"] == [8] and a["strides"] == [4], n.name
            assert a.get("group", 1) == 1 and a.get("pads", [0, 0]) == [0, 0], n.name
            assert a.get("dilations", [1]) == [1] and not a.get("output_padding"), n.name
            rw.phased_conv_transpose(base, x, xs, n.input[1], n.input[2] if len(n.input) > 2 else "", y)
        else:
            if xs[-1] <= LIMIT:
                continue
            assert a.get("group", 1) == 1, n.name
            b = n.input[2] if len(n.input) > 2 else ""
            rw.blocked_conv(base, x, xs, n.input[1], b, a["kernel_shape"][0], a.get("strides", [1])[0],
                            a.get("dilations", [1])[0], a.get("pads", [0, 0]), y)
        dropped.add(n.name)
    kept = [n for n in g.node if n.name not in dropped]
    del g.node[:]
    g.initializer.extend(rw.new_inits)
    g.node.extend(topological(kept + rw.nodes, g))
    used = {i for n in g.node for i in n.input}
    unused = [t for t in g.initializer if t.name not in used]
    for t in unused:
        g.initializer.remove(t)
    print(f"rewrote {len(dropped)} nodes, removed {len(unused)} unused weights", file=sys.stderr)
    return model


def topological(nodes: list, graph) -> list:
    ready = {i.name for i in graph.input} | {t.name for t in graph.initializer} | {""}
    ready |= {o for n in nodes if n.op_type == "Constant" for o in n.output if not n.input}
    out, pending = [], list(nodes)
    while pending:
        rest = []
        for n in pending:
            if all(i in ready for i in n.input):
                out.append(n)
                ready.update(n.output)
            else:
                rest.append(n)
        if len(rest) == len(pending):
            missing = sorted({i for n in rest for i in n.input if i not in ready})[:5]
            sys.exit(f"the rewritten graph reads tensors nothing makes: {missing}")
        pending = rest
    return out


def export(out_dir: Path, src: Path | None) -> Path:
    import onnx

    out_dir.mkdir(parents=True, exist_ok=True)
    model = onnx.load(source(src, out_dir))
    core = rewrite(cut(model))
    core.producer_name = "backspn scripts/export_stem_model.py"
    core.producer_version = "1"
    del core.metadata_props[:]
    entry = core.metadata_props.add()
    entry.key, entry.value = "COREML_CACHE_KEY", CACHE_KEY
    onnx.checker.check_model(core)
    path = out_dir / OUT_FILE
    onnx.save(core, path)
    return path


def main() -> None:
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    path = export(Path(sys.argv[1]), Path(sys.argv[2]) if len(sys.argv) == 3 else None)
    print(f"{path}\nMODEL_SHA256 = {sha256(path)}\nMODEL_SIZE = {path.stat().st_size}")


if __name__ == "__main__":
    main()
