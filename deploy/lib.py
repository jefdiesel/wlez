#!/usr/bin/env python3
"""Helpers for deploy/deploy-testnet.sh (standard library only; no keys ever pass through here).

  lib.py profile-read FILE                            read JSON network profile (refuses key-like fields)
  lib.py network-check RPC CHANNEL ZONE VER           check chain channel, zone, and LEZ version vs pins
  lib.py header-info RPC PROGRAM                      JSON {image_id, immutable} from program loader header (exit 1: none)
  lib.py settings-info RPC PROGRAM                    JSON {version, token_program, definition, name} from settings PDA (exit 1: uninit)
  lib.py check-images EXPECTED WLEZ_ELF WLEZ_IMAGE    check ELF image ID (and optional sha256) against expected-image-ids.txt
  lib.py write-profile OUT TEMPLATE_PROFILE WLEZ_ID   write updated network profile with programs.wlez_program set
  lib.py self-test                                    offline self-tests
"""
from __future__ import annotations

import base64
import hashlib
import json
import struct
import sys
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
VERSIONS_FILE = HERE.parent / "networks" / "lez-versions.json"
B58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
LOADER = bytes([0xFE] * 32)
PDA_PREFIX = b"/LEE/v0.2/AccountId/PDA/".ljust(32, b"\0")
SETTINGS_SEED_DOMAIN = b"/wlez/v1/settings"
STATE_VERSION = 1
FORBIDDEN = ("key", "secret", "password", "mnemonic", "phrase", "seed")


def b58encode(data: bytes) -> str:
    n = int.from_bytes(data, "big")
    out = ""
    while n:
        n, r = divmod(n, 58)
        out = B58[r] + out
    return "1" * (len(data) - len(data.lstrip(b"\0"))) + out


def b58decode(text: str) -> bytes:
    n = 0
    for c in text:
        n = n * 58 + B58.index(c)
    raw = n.to_bytes((n.bit_length() + 7) // 8, "big") if n else b""
    return b"\0" * (len(text) - len(text.lstrip("1"))) + raw


def account(text: str) -> bytes:
    text = text.strip()
    if "/" in text:
        text = text.split("/", 1)[1]
    if len(text) == 64 and all(c in "0123456789abcdefABCDEF" for c in text):
        raw = bytes.fromhex(text)
    else:
        raw = b58decode(text)
    if len(raw) != 32:
        raise ValueError(f"not a 32-byte account id: {text}")
    return raw


def rpc_try(rpc_url: str, method: str, params=None):
    body = json.dumps(
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": [] if params is None else params,
        }
    ).encode()
    req = urllib.request.Request(
        rpc_url, data=body, headers={"Content-Type": "application/json"}
    )
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            answer = json.loads(resp.read().decode())
    except urllib.error.HTTPError as exc:
        answer = json.loads(exc.read().decode())
    return answer.get("result"), answer.get("error")


def rpc(rpc_url: str, method: str, params=None):
    result, error = rpc_try(rpc_url, method, params)
    if error:
        raise RuntimeError(f"{method}: {error}")
    return result


def actor_state(rpc_url: str, acct: bytes, program: bytes) -> bytes:
    res = rpc(
        rpc_url,
        "getAccountView",
        [{"account_id": b58encode(acct), "program_account_id": b58encode(program)}],
    )
    if not res:
        return b""
    data = res.get("data") or {}
    states = data.get("actor_states") or data.get("shards") or {}
    arr = states.get(b58encode(program))
    if not arr:
        return b""
    if isinstance(arr, str):
        return base64.b64decode(arr)
    return bytes(arr)


def scan_forbidden(obj, path: str = "") -> list[str]:
    found = []
    if isinstance(obj, dict):
        for k, v in obj.items():
            p = f"{path}.{k}" if path else k
            if any(word in k.lower() for word in FORBIDDEN) and not k.lower().endswith(
                ("_file", "_id", "image_ids")
            ):
                found.append(p)
            found += scan_forbidden(v, p)
    return found


def cmd_profile_read(args: list[str]) -> int:
    profile = json.loads(Path(args[0]).read_text())
    bad = scan_forbidden(profile)
    if bad:
        print(
            json.dumps(
                {
                    "ok": False,
                    "errors": [f"key-like field in profile: {b}" for b in bad],
                }
            )
        )
        return 1
    print(json.dumps({"ok": True, **profile}))
    return 0


def decode_hex_result(val) -> str:
    if isinstance(val, str):
        return val.strip().removeprefix("0x").removeprefix("0X").lower()
    if isinstance(val, list):
        return bytes(int(b) for b in val).hex()
    return ""


def network_check(
    rpc_url: str, expected_channel: str, expected_zone: str, lez_version: str
) -> dict:
    table = json.loads(VERSIONS_FILE.read_text())["versions"]
    errors = []
    channel_raw, _ = rpc_try(rpc_url, "getChannelId")
    channel = decode_hex_result(channel_raw)
    if expected_channel and channel != expected_channel.lower():
        errors.append(f"channel {channel}, expected {expected_channel}")
    zone_raw, zerr = rpc_try(rpc_url, "getZoneId")
    zone = decode_hex_result(zone_raw) or None
    version = lez_version or None
    if version and version not in table:
        errors.append(f"LEZ {version} is not in networks/lez-versions.json")
    if not version:
        signs = sorted(
            (v for v, e in table.items() if e.get("signs_zone")),
            key=lambda v: [int(x) for x in v.split(".")],
        )
        version = signs[-1] if zone and signs else None
        if not version:
            errors.append(f"can't tell the LEZ version of {rpc_url} ({zerr})")
    if expected_zone and zone != expected_zone.lower():
        errors.append(f"zone {zone}, expected {expected_zone}")
    return {
        "ok": not errors,
        "channel_id": channel,
        "zone_id": zone or "",
        "lez_version": version or "",
        "errors": errors,
    }


def cmd_network_check(args: list[str]) -> int:
    rpc_url, channel, zone, version = (args + ["", "", "", ""])[:4]
    out = network_check(rpc_url, channel.strip(), zone.strip(), version.strip())
    print(json.dumps(out))
    return 0 if out["ok"] else 1


def header_info(rpc_url: str, program_text: str) -> dict | None:
    st = actor_state(rpc_url, account(program_text), LOADER)
    # LoaderEntry::Header: tag 0 (1), image_id (32), first_segment (32), immutable (1) = 66 bytes.
    if len(st) == 66 and st[0] == 0:
        return {"image_id": st[1:33].hex(), "immutable": bool(st[65])}
    return None


def cmd_header_info(args: list[str]) -> int:
    info = header_info(args[0], args[1])
    if info:
        print(json.dumps(info))
        return 0
    return 1


def settings_address(program_bytes: bytes) -> bytes:
    seed = hashlib.sha256(SETTINGS_SEED_DOMAIN).digest()
    return hashlib.sha256(PDA_PREFIX + program_bytes + seed).digest()


def decode_wlez_settings(raw: bytes) -> dict | None:
    if not raw:
        return None
    # Borsh WlezState::Settings(Settings):
    #   variant: u8 (0)
    #   version: u8 (1)
    #   token_program: [u8; 32]
    #   definition: [u8; 32]
    #   name_len: u32 LE
    #   name: utf8 bytes
    if len(raw) < 70:
        raise ValueError(f"wlez settings state too short ({len(raw)} bytes)")
    variant = raw[0]
    if variant != 0:
        raise ValueError(f"unexpected WlezState variant {variant} at settings PDA")
    version = raw[1]
    if version != STATE_VERSION:
        raise ValueError(f"unexpected Settings version {version}")
    token_program = raw[2:34]
    definition = raw[34:66]
    (name_len,) = struct.unpack("<I", raw[66:70])
    if len(raw) != 70 + name_len:
        raise ValueError(
            f"settings length mismatch: expected {70 + name_len}, got {len(raw)}"
        )
    name = raw[70:].decode("utf-8")
    return {
        "version": version,
        "token_program": b58encode(token_program),
        "definition": b58encode(definition),
        "name": name,
    }


def cmd_settings_info(args: list[str]) -> int:
    prog = account(args[1])
    st = actor_state(args[0], settings_address(prog), prog)
    decoded = decode_wlez_settings(st)
    if decoded:
        print(json.dumps(decoded))
        return 0
    return 1


def load_expected(path: str | Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in Path(path).read_text().splitlines():
        line = line.split("#", 1)[0].strip()
        if "=" in line:
            k, v = (x.strip() for x in line.split("=", 1))
            out[k] = v.lower()
    return out


def check_images(expected_path: str | Path, elf: str | Path, image: str) -> dict:
    exp = load_expected(expected_path)
    errors = []
    want_id = exp.get("wlez_image_id", "")
    want_sha = exp.get("wlez_elf_sha256", "")
    if not want_id:
        errors.append(f"{expected_path} pins no wlez_image_id (populate it from reproducible build)")
    elif len(want_id) != 64 or not all(c in "0123456789abcdef" for c in want_id):
        errors.append(f"{expected_path}: wlez_image_id '{want_id}' is not 64 hex chars")
    elif image.lower() != want_id:
        errors.append(f"wlez: ELF image {image.lower()}, pinned {want_id}")
    if want_sha:
        sha = hashlib.sha256(Path(elf).read_bytes()).hexdigest()
        if sha != want_sha:
            errors.append(f"wlez: ELF sha256 {sha}, pinned {want_sha}")
    return {"ok": not errors, "errors": errors}


def cmd_check_images(args: list[str]) -> int:
    out = check_images(args[0], args[1], args[2])
    print(json.dumps(out))
    return 0 if out["ok"] else 1


def cmd_write_profile(args: list[str]) -> int:
    out_path, template_path, wlez_program = args[0], args[1], args[2]
    profile = json.loads(Path(template_path).read_text())
    programs = profile.setdefault("programs", {})
    programs["wlez_program"] = b58encode(account(wlez_program))
    Path(out_path).write_text(json.dumps(profile, indent=2) + "\n")
    print(out_path)
    return 0


def cmd_self_test() -> int:
    sample = bytes(range(32))
    assert b58decode(b58encode(sample)) == sample
    assert account("Public/" + b58encode(sample)) == sample
    assert account(sample.hex()) == sample
    assert scan_forbidden({"a": "1", "keys": {"secret": "2"}}) == ["keys", "keys.secret"]
    assert scan_forbidden({"expected_image_ids_file": "x", "zone_id": "y"}) == []

    # Borsh Settings round-trip check.
    tp = bytes([0x22] * 32)
    defn = bytes([0x33] * 32)
    name = b"wLEZ"
    raw = bytes([0, 1]) + tp + defn + struct.pack("<I", len(name)) + name
    decoded = decode_wlez_settings(raw)
    assert decoded == {
        "version": 1,
        "token_program": b58encode(tp),
        "definition": b58encode(defn),
        "name": "wLEZ",
    }
    assert decode_wlez_settings(b"") is None

    import tempfile

    with tempfile.TemporaryDirectory() as d:
        elf = Path(d, "wlez_guest.bin")
        elf.write_bytes(b"guest-elf-bytes")
        sha = hashlib.sha256(b"guest-elf-bytes").hexdigest()
        exp = Path(d, "expected.txt")
        exp.write_text(f"# test\nwlez_image_id = {'ab' * 32}\nwlez_elf_sha256 = {sha}\n")
        assert check_images(exp, elf, "ab" * 32)["ok"]
        assert not check_images(exp, elf, "cd" * 32)["ok"]
        empty_exp = Path(d, "empty.txt")
        empty_exp.write_text("wlez_image_id =\nwlez_elf_sha256 =\n")
        assert not check_images(empty_exp, elf, "ab" * 32)["ok"]

        # Test profile writing against networks/lez-testnet.json.
        testnet_profile = HERE.parent / "networks" / "lez-testnet.json"
        if testnet_profile.is_file():
            raw_prof = json.loads(testnet_profile.read_text())
            assert not scan_forbidden(raw_prof)
            assert raw_prof["programs"]["token"] == "FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y"
            out_prof = Path(d, "out-testnet.json")
            wlez_id = b58encode(bytes([0x44] * 32))
            assert cmd_write_profile([str(out_prof), str(testnet_profile), wlez_id]) == 0
            written = json.loads(out_prof.read_text())
            assert written["programs"]["wlez_program"] == wlez_id
            assert written["programs"]["token"] == "FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y"

    print("deploy/lib.py self-test ok")
    return 0


def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    cmd, args = sys.argv[1], sys.argv[2:]
    table = {
        "profile-read": cmd_profile_read,
        "network-check": cmd_network_check,
        "header-info": cmd_header_info,
        "settings-info": cmd_settings_info,
        "check-images": cmd_check_images,
        "write-profile": cmd_write_profile,
    }
    if cmd == "self-test":
        return cmd_self_test()
    if cmd not in table:
        print(__doc__)
        return 2
    return table[cmd](args)


if __name__ == "__main__":
    sys.exit(main())
