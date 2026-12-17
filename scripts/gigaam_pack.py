"""Build the optional WinDive GigaAM v4 CPU pack on Windows x64. See gigaam.md."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile

REVISION = "323ca6982c2238f9a7dd728e769dce09e1bcb908"
CHECKPOINT = "ba841f31bfbaaadb0bf6501549e6875d5881b77285ba68e1479b381e74d32ba3"


def sha(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def export(base):
    source = base / "GigaAM"
    revision = subprocess.check_output(["git", "-C", source, "rev-parse", "HEAD"], text=True)
    if revision.strip() != REVISION or sha(base / "v4_ctc.ckpt") != CHECKPOINT:
        raise ValueError("Unexpected GigaAM source revision or model")
    sys.path.insert(0, str(source))
    import gigaam
    import numpy as np
    import torch

    torch.set_num_threads(2)
    root = base / "payload/network"
    root.mkdir(parents=True, exist_ok=True)
    stream = gigaam.load_model("v4_ctc", streaming=True, future_context_ms=160,
                               device="cpu", download_root=str(base))
    mel = stream.model.preprocessor.featurizer[0]
    np.save(root / "mel.npy", mel.mel_scale.fb.numpy())
    np.save(root / "window.npy", mel.spectrogram.window.numpy())
    labels = stream.model.decodings["raw"].tokenizer.vocab
    (root / "raw.json").write_text(json.dumps(list(labels)), encoding="utf8")
    stream.to_onnx(str(root), dynamic_context=False)


def files(base):
    yield "GigaAM-LICENSE", base / "GigaAM/LICENSE"
    root = base / "payload"
    for name in ("window.npy", "mel.npy", "raw.json", "streaming.json",
                 "v4_ctc_160ms_stream_frontend.onnx", "v4_ctc_160ms_stream_step.onnx",
                 "v4_ctc_160ms_raw_ctc.onnx"):
        yield "network/" + name, root / "network" / name
    for folder in ("numpy", "numpy.libs", "numpy-2.3.5.dist-info",
                   "onnxruntime", "onnxruntime-1.23.2.dist-info"):
        for item in sorted((root / "runtime" / folder).rglob("*")):
            if not item.is_file() or item.suffix in (".pyc", ".pyo", ".pth"):
                continue
            if "tests" in item.parts or "__pycache__" in item.parts:
                continue
            if folder.endswith(".dist-info") and item.name not in ("LICENSE.txt", "METADATA", "WHEEL"):
                continue
            if folder == "onnxruntime" and "capi" not in item.parts and item.parent.name != folder:
                continue
            yield item.relative_to(root).as_posix(), item


def pack(base, destination):
    manifest = {}
    with zipfile.ZipFile(destination, "x") as z:
        for name, source in files(base):
            manifest[name] = sha(source)
            info = zipfile.ZipInfo(name)
            info.compress_type = zipfile.ZIP_DEFLATED
            with z.open(info, "w") as dst, source.open("rb") as src:
                shutil.copyfileobj(src, dst, 1024 * 1024)
        raw = json.dumps(manifest, sort_keys=True, separators=(",", ":")).encode()
        z.writestr(zipfile.ZipInfo("manifest.json"), raw)
    print("MANIFEST_SHA256", hashlib.sha256(raw).hexdigest())
    print("PACK_SHA256", sha(destination))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--export", action="store_true")
    args = parser.parse_args()
    if args.export:
        export(args.base.resolve())
    pack(args.base.resolve(), args.destination)
