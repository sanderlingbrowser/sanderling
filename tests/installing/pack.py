"""Packs the folder `tool` as Chrome does, into the files that tests/installing.rs adds.

The key is made anew and thrown away, so all files have to be made together. Needs `openssl`.
"""

import hashlib
import io
import json
import pathlib
import struct
import subprocess
import tempfile
import zipfile

HERE = pathlib.Path(__file__).parent
TIME = (2026, 1, 1, 0, 0, 0)


def openssl(*arguments, data=None):
    return subprocess.run(
        ["openssl", *arguments], input=data, stdout=subprocess.PIPE, check=True
    ).stdout


def archive(version, change=lambda manifest: None):
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w", zipfile.ZIP_DEFLATED) as file:
        for path in sorted((HERE / "tool").rglob("*")):
            if path.is_dir():
                continue
            content = path.read_bytes()
            if path.name == "manifest.json":
                manifest = json.loads(content)
                manifest["version"] = version
                change(manifest)
                content = json.dumps(manifest, indent=4).encode()
            name = path.relative_to(HERE / "tool").as_posix()
            file.writestr(zipfile.ZipInfo(name, TIME), content, zipfile.ZIP_DEFLATED)
    return output.getvalue()


def varint(number):
    output = b""
    while number > 0x7F:
        output += bytes([number & 0x7F | 0x80])
        number >>= 7
    return output + bytes([number])


def field(number, content):
    return varint(number << 3 | 2) + varint(len(content)) + content


def crx(content, keys, own):
    """`keys` are pairs of a field's number and the file of a private key."""
    public = [openssl("pkey", "-in", key, "-pubout", "-outform", "DER") for _, key in keys]
    signed = field(1, hashlib.sha256(public[own]).digest()[:16])
    message = b"CRX3 SignedData\0" + struct.pack("<I", len(signed)) + signed + content
    header = b""
    for (number, key), der in zip(keys, public):
        signature = openssl("dgst", "-sha256", "-sign", key, data=message)
        header += field(number, field(1, der) + field(2, signature))
    header += field(10000, signed)
    return b"Cr24" + struct.pack("<II", 3, len(header)) + header + content


with tempfile.TemporaryDirectory() as folder:
    rsa, curve = f"{folder}/rsa.pem", f"{folder}/curve.pem"
    openssl("genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", rsa)
    openssl(
        "genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256", "-out", curve
    )
    key = openssl("pkey", "-in", rsa, "-pubout", "-outform", "DER")
    key = openssl("base64", "-A", data=key).decode()

    # The store signs with a key of its own too.
    both = [(2, rsa), (3, curve)]
    source = "https://updates.example/tools.xml"
    for version, more in [("1.0", []), ("1.1", []), ("1.2", ["tabs"])]:
        def change(manifest):
            manifest.update(update_url=source)
            manifest["permissions"] += more

        (HERE / f"tool-{version}.crx").write_bytes(crx(archive(version, change), both, 0))
    # Says that it is the same extension, and is not signed.
    same = archive("1.2", lambda manifest: manifest.update(key=key))
    (HERE / "same-id.zip").write_bytes(same)
    (HERE / "tool.zip").write_bytes(
        archive("2.0", lambda manifest: manifest.update(name="Other tool"))
    )
