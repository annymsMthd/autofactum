"""Import only the disposable CA into a new NSS SQLite DB, never host trust.

Use the system NSS library (the same database format as certutil -A -t C,,).
"""
from ctypes import CDLL, POINTER, Structure, byref, c_char_p, c_int, c_uint, c_void_p
from pathlib import Path
import sys

ca, directory = map(Path, sys.argv[1:])
directory.mkdir(mode=0o700)

nss = CDLL("libnss3.so")
smime = CDLL("libsmime3.so")


class Trust(Structure):
    _fields_ = [(name, c_uint) for name in ("ssl", "email", "objectSigning")]


def bind(lib, name, result, *arguments):
    function = getattr(lib, name)
    function.restype = result
    function.argtypes = arguments
    return function


def require(ok):
    if not ok:
        error = bind(nss, "PORT_GetError", c_int)()
        raise RuntimeError(f"disposable NSS trust setup failed (NSS error {error})")


require(bind(nss, "NSS_InitReadWrite", c_int, c_char_p)(f"sql:{directory}".encode()) == 0)
cert_bytes = ca.read_bytes()
cert = bind(smime, "CERT_DecodeCertFromPackage", c_void_p, c_char_p, c_int)(
    cert_bytes, len(cert_bytes)
)
slot = bind(nss, "PK11_GetInternalKeySlot", c_void_p)()
require(cert and slot)
try:
    if bind(nss, "PK11_NeedUserInit", c_int, c_void_p)(slot):
        require(bind(nss, "PK11_InitPin", c_int, c_void_p, c_char_p, c_char_p)(
            slot, None, b""
        ) == 0)
    require(bind(nss, "PK11_ImportCert", c_int, c_void_p, c_void_p, c_void_p, c_char_p, c_int)(
        slot, cert, None, b"Disposable review CA", 0
    ) == 0)
    trust = Trust()
    require(bind(nss, "CERT_DecodeTrustString", c_int, POINTER(Trust), c_char_p)(
        byref(trust), b"C,,"
    ) == 0)
    db = bind(nss, "CERT_GetDefaultCertDB", c_void_p)()
    require(bind(nss, "CERT_ChangeCertTrust", c_int, c_void_p, c_void_p, POINTER(Trust))(
        db, cert, byref(trust)
    ) == 0)
finally:
    bind(nss, "CERT_DestroyCertificate", None, c_void_p)(cert)
    bind(nss, "PK11_FreeSlot", None, c_void_p)(slot)
    require(bind(nss, "NSS_Shutdown", c_int)() == 0)
