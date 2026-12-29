# From the bundled source directory, with stable x64 MSVC rustc.
from pathlib import Path
import subprocess
flags = ["rustc","--edition=2024","-Copt-level=3","-Cpanic=abort","-Ctarget-feature=+crt-static","-Clink-arg=/Brepro","-Clink-arg=/DEBUG:NONE","-Cstrip=symbols","--remap-path-prefix="+str(Path.cwd())+"=."]
subprocess.run(flags+["--cfg",'feature="std"',"--crate-name=tinyasr","--crate-type=rlib","src/lib.rs","-o","libtinyasr.rlib"],check=True)
subprocess.run(flags+["--extern","tinyasr=libtinyasr.rlib","main.rs","-o","../tinyasr.exe"],check=True)
Path("libtinyasr.rlib").unlink()
Path("../tinyasr.pdb").unlink(missing_ok=True)
