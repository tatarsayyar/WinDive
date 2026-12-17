"""Compile the actual WinDive feed verifier. No downloads or installations."""
import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess

import pytest

pytestmark = pytest.mark.skipif(os.name != "nt", reason="Requires Windows .NET Framework")


@pytest.fixture
def feed(tmp_path):
    from cryptography.hazmat.primitives.asymmetric import rsa

    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    pub = key.public_key().public_numbers()
    modulus = base64.b64encode(pub.n.to_bytes(256, "big")).decode()
    public = tmp_path / "updates.pub"
    public.write_text(
        f"<RSAKeyValue><Modulus>{modulus}</Modulus><Exponent>AQAB</Exponent></RSAKeyValue>",
        encoding="ascii",
    )
    test = tmp_path / "test.cs"
    test.write_text(r"""
using System;
using System.Reflection;
[assembly: AssemblyVersion("1.2.3.0")]
class Test {
    static int Main(string[] args){
        try{
            if(args.Length>1){ Console.WriteLine(Updates.Repository(args[1]));return 0; }
            var u=Updates.Find(args[0]);
            Console.WriteLine(u.Installer!=null ? "ready" :
                (u.Message.Contains("не настроен") ? "offline" : "current"));
            return 0;
        }catch(Exception e){Console.Error.WriteLine(e.GetType().Name);return 1;}
    }
}
""", encoding="utf-8")
    desktop = Path(__file__).resolve().parents[1] / "clients/windows/desktop"
    csc = Path(os.environ["WINDIR"]) / "Microsoft.NET/Framework64/v4.0.30319/csc.exe"
    exe = tmp_path / "test.exe"
    subprocess.run([csc, "/nologo", "/codepage:65001", "/r:System.Web.Extensions.dll",
                    f"/resource:{public},updates.pub", f"/out:{exe}", test, desktop / "Updates.cs"],
                   check=True, timeout=20)

    def run(expected, *args):
        result = subprocess.run([exe, tmp_path, *args], capture_output=True, timeout=10)
        if expected == "reject":
            assert result.returncode == 1, result
        else:
            assert result.returncode == 0, result
            assert result.stdout.strip().decode("ascii") == expected

    return tmp_path, key, run


def signed(key, version, body=b"test bytes", product="WinDive-Windows-x64"):
    from cryptography.hazmat.primitives import hashes
    from cryptography.hazmat.primitives.asymmetric import padding

    digest = hashlib.sha256(body).hexdigest().upper()
    sig = key.sign(f"{product}\n{version}\n{digest}".encode(), padding.PKCS1v15(), hashes.SHA256())
    return {"version": version, "sha256": digest, "product": product,
            "signature": base64.b64encode(sig).decode()}


def test_update_isolated_from_upstream_and_clear_when_unconfigured(feed):
    home, key, run = feed
    run("offline")
    folder = home / "Updates"
    (folder / "Freefall-Windows.json").write_text("{}")
    run("offline")
    run("https://github.com/test-user/test-feed/releases/latest/download/", "test-user/test-feed")
    for invalid in ("test-user/..", "test-user/feed/x", "user/repo?token", "WalidBoulanouar/Freefall"):
        run("reject", invalid)
    # Invalid schemes and explicit upstream URLs fail before any HTTP request.
    for cfg in ("file:///local", "http://invalid.test", "https://github.com/walidboulanouar/freefall/"):
        (home / "update-url.txt").write_text(cfg)
        run("reject")


def test_update_signature_package_identity_and_replay(feed):
    home, key, run = feed
    run("offline")
    folder = home / "Updates"

    def stage(doc, body=b"test bytes"):
        (folder / "WinDive-Windows.json").write_text(json.dumps(doc))
        (folder / f"WinDive-{doc['version']}-x64.msi").write_bytes(body)

    for version in ("1.2.3", "1.1.0"):
        stage(signed(key, version))
        run("current")
    good = signed(key, "1.3.0")
    for bad in (dict(good, version="1.4.0"), dict(good, sha256="A" * 64),
                dict(good, signature="AA=="), signed(key, "1.3.0", product="Freefall-Windows-x64"),
                signed(key, "1.3.0.1"), signed(key, "1.3.70000")):
        stage(bad)
        run("reject")
    stage(signed(key, "2.0.0"), b"not the signed MSI")
    run("reject")
    stage(good)
    run("ready")
    run("ready")
    stage(signed(key, "1.2.9"))
    run("reject")
    stage(signed(key, "1.3.0", b"replacement"), b"replacement")
    run("reject")
    stage(signed(key, "1.4.0"))
    run("ready")
