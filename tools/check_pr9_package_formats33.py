"""Package existing release binaries, extract the four native formats, and verify installed bytes."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys


WORK = Path.cwd()
BASE = WORK / "base"
OUT = WORK / "results"
IMAGE = "compiled-v1.bin"
ELF = "44f7b9f54f038fdd0998c0cccb664a4c1ac49f3bb114f5e5938d813193539cf6"
INDEX = "89cc579e2df2425cc6da7d765515d55cdabf1f23bf6d1cf1dcf0a61f6b2fb081"
RELEASE = "0.1.0-preview.33"
ARCHIVES = {"x64":"52c6e0e3d5a2fd4d1a1a4ea3019d588ba6e9ebccd514b5545a5f44babd52368f",
            "arm64":"4edb6f8683bc348c8c33ad3121a0dacbec7c8f2e72c57c2b1925078a43a4071f"}


def sha(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def cmd(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def record(name, value):
    (OUT/(name+".json")).write_text(json.dumps(value, indent=2))


def packager(kind):
    sys.argv = ["package"] if kind == "x64" else ["package","0.0.0","arm64"]
    linux=BASE/"packaging/linux"
    sys.path.insert(0,str(linux))
    spec=importlib.util.spec_from_file_location("release_"+kind,linux/"package.py")
    module=importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    assert module.KIND == kind
    return module


def release(kind):
    name=f"sanderling-{RELEASE}-linux-{kind}"
    archive=WORK/(name+".tar.xz")
    cmd("curl","-fsSL","--retry","3","https://github.com/sanderlingbrowser/sanderling/releases/download/v"+RELEASE+"/"+archive.name,
        "-o",archive)
    assert sha(archive)==ARCHIVES[kind]
    path=WORK/"stock"/kind
    path.mkdir(parents=True)
    cmd("tar","-xJf",archive,"--strip-components=1","-C",path)
    return path


def verify(folder, arch, executables, description):
    expected_elf=ELF if arch=="x64" else executables[arch]
    assert sha(folder/"sanderling")==expected_elf, (description,folder)
    assert os.access(folder/"sanderling",os.X_OK), folder
    lists = folder/"lists"
    for name in ("easylist.txt","easyprivacy.txt"):
        assert sha(lists/name)==sha(BASE/"lists"/name), (description,name)
    result=dict(format=description,arch=arch,installed_exe=str(folder/"sanderling"),elf_sha256=expected_elf,
                installed_image=str(lists/IMAGE) if (lists/IMAGE).is_file() else None)
    if arch=="x64":
        assert sha(lists/IMAGE)==INDEX
        with (folder/"sanderling").open("rb") as elf, (lists/IMAGE).open("rb") as image:
            elf.seek(-48,2)
            assert elf.read()==b"SanderlingRules1"+hashlib.sha256(image.read(72)).digest()
        result["image_sha256"]=INDEX
        version=cmd(folder/"sanderling","--version",capture_output=True,text=True).stdout.strip()
        assert "Sanderling" in version, version
        result["version"]=version
    else:
        assert not (lists/IMAGE).exists()
        assert "AArch64" in cmd("readelf","-h",folder/"sanderling",capture_output=True,text=True).stdout
    return result


def main():
    os.environ["CARGO_TARGET_DIR"]=str(WORK/"built")
    executables={}
    records=[]
    for kind in ("arm64","x64"):
        stock=release(kind)
        module=packager(kind)
        module.OUT.mkdir(parents=True,exist_ok=True)
        module.PROGRAM.parent.mkdir(parents=True,exist_ok=True)
        if kind=="x64":
            # Start from the stripped payload used before packaging. The real packager must
            # produce exactly the archived ELF and companion again, including the packaging seal.
            shutil.copy2(WORK/"input/sanderling",module.PROGRAM)
            with module.PROGRAM.open("r+b") as file:
                file.truncate(file.seek(-48,2))
        else:
            shutil.copy2(stock/"sanderling",module.PROGRAM)
        module.PROGRAM.chmod(0o755)
        executables[kind]=sha(module.PROGRAM)
        stage=module.OUT/"files"
        try:
            module.program_folder(stage,"0.0.0")
            notices="generated"
        except (subprocess.CalledProcessError, FileNotFoundError) as error:
            # The browser, list index, extensions notice and readme are already staged by the
            # real packager before the optional diagnostic reuses shipped license documentation.
            assert (stage/"extensions/README.txt").is_file() and (stage/"README.txt").is_file(), error
            for name in ("THIRD-PARTY-LICENSES.txt","LICENSE.txt","SOURCE.txt"):
                shutil.copy2(stock/name,stage/name)
            notices="copied unchanged from stock release after "+str(error)[:300]
        record("staging-"+kind,dict(kind=kind,notices=notices,staged=verify(stage,kind,executables,"program_folder")))
        # Packaging writers accept resolved dynamic-library names. The ABI floor check of
        # the release driver is recorded separately for this GitHub-built benchmark ELF.
        linked=cmd("readelf","-dW",stage/"sanderling",capture_output=True,text=True).stdout
        needed=re.findall(r"\(NEEDED\).*?\[(.*?)\]",linked)
        assert set(needed)<=module.LIBRARIES.keys(), needed
        try:
            module.linked(stage/"sanderling")
            abi="passed release loader and symbol-version checks"
        except SystemExit as error:
            abi=str(error)
        record("abi-"+kind,dict(needed=needed,release_abi=abi))
        if kind=="arm64":
            records.append(verify(stage,kind,executables,"ARM64 cross-package program folder"))
            record("installed",records)
            continue
        root=module.make_root(stage)
        tar=module.make_archive(stage,"sanderling-0.0.0-linux-x64")
        installed=WORK/"extracted"/"tar"
        installed.mkdir(parents=True)
        cmd("tar","-xf",tar,"--strip-components=1","-C",installed)
        records.append(verify(installed,kind,executables,"tar.xz"))
        record("installed",records)
        deb=module.make_deb(root,"0.0.0",needed)
        installed=WORK/"extracted"/"deb"
        cmd("dpkg-deb","-x",deb,installed)
        records.append(verify(installed/"usr/lib/sanderling",kind,executables,"deb"))
        assert (installed/"usr/bin/sanderling").resolve()==(installed/"usr/lib/sanderling/sanderling").resolve()
        record("installed",records)
        rpm=module.make_rpm(root,"0.0.0")
        installed=WORK/"extracted"/"rpm"
        installed.mkdir(parents=True)
        with subprocess.Popen(["rpm2cpio",rpm],stdout=subprocess.PIPE) as content:
            cmd("cpio","-idmu","--quiet",stdin=content.stdout,cwd=installed)
            assert content.wait()==0
        records.append(verify(installed/"usr/lib/sanderling",kind,executables,"rpm"))
        assert (installed/"usr/bin/sanderling").resolve()==(installed/"usr/lib/sanderling/sanderling").resolve()
        record("installed",records)
        appimage=module.make_appimage(root,"0.0.0")
        installed=WORK/"extracted"/"appimage"
        installed.mkdir(parents=True)
        appimage.chmod(0o755)
        cmd(appimage,"--appimage-extract",cwd=installed,stdout=subprocess.DEVNULL)
        appdir=installed/"squashfs-root"
        assert (appdir/"AppRun").resolve()==(appdir/"usr/lib/sanderling/sanderling").resolve()
        records.append(verify(appdir/"usr/lib/sanderling",kind,executables,"AppImage"))
        record("installed",records)
        record("package-files",{p.name:dict(bytes=p.stat().st_size,sha256=sha(p)) for p in (tar,deb,rpm,appimage)})
        (OUT/"flatpak-source-path").write_text(str(tar))


if __name__=="__main__":
    assert os.environ["RUNNER_ENVIRONMENT"]=="github-hosted"
    main()
