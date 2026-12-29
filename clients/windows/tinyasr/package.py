"""Build the optional, standalone GPL recognizer and bundle its corresponding source."""
from pathlib import Path
import concurrent.futures, gzip, hashlib, json, shutil, subprocess, sys, tempfile, urllib.request, zipfile

REV = "8bdecc4d2bdd3eb53f3c7961372f8b102ea86dd0"
BASE = "https://raw.githubusercontent.com/dkaraush/tinyasr/" + REV + "/"
ROOT = Path(__file__).resolve().parent
def get(url):
    with urllib.request.urlopen(url, timeout=60) as res:
        return res.read()

def build(path):
    src = path / "source"
    src.mkdir()
    files = json.loads(get("https://api.github.com/repos/dkaraush/tinyasr/git/trees/" + REV + "?recursive=1"))["tree"]
    def fetch(item):
        name = item["path"]
        if item["type"] != "blob" or not (name.startswith("src/") or name in
            ("Cargo.toml","LICENSE","LICENSE-EXCEPTION.md","README.md","models/en-ru-uk.tzf.gz","models/silero_vad.onnx.gz")):
            return
        data = get(BASE + name)
        if hashlib.sha1(("blob %d\0" % len(data)).encode() + data).hexdigest() != item["sha"]:
            raise ValueError(name)
        dst = src / name
        if name.endswith(".gz"):
            dst = path / dst.stem
            data = gzip.decompress(data)
        dst.parent.mkdir(exist_ok=True, parents=True)
        dst.write_bytes(data)
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        list(pool.map(fetch,files))
    for name in ("main.rs","package.py","build.py"):
        shutil.copyfile(ROOT/name,src/name)
    subprocess.run([sys.executable,"build.py"],cwd=src,check=True)
    archive = Path(sys.argv[1]).resolve()
    with zipfile.ZipFile(archive,"w",zipfile.ZIP_DEFLATED,compresslevel=6) as z:
        for f in sorted(path.rglob("*")):
            if f.is_file():
                z.writestr(zipfile.ZipInfo(f.relative_to(path).as_posix()),f.read_bytes(),zipfile.ZIP_DEFLATED)
    def digest(f): return hashlib.sha256(f.read_bytes()).hexdigest()
    print(json.dumps(dict(zip=digest(archive),binary=digest(path/"tinyasr.exe"),revision=REV)))

if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        build(Path(tmp))
