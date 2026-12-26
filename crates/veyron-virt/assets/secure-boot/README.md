# Secure Boot certificates

Public certificates of Microsoft, unchanged, from
<https://github.com/microsoft/secureboot_objects> (`PreSignedObjects`,
BSD-2-Clause-Patent, see `LICENSE.txt`). They contain no private keys.

| File | Variable | Purpose |
|---|---|---|
| `pk-windows-oem-devices.der` | PK | Owner of the key list |
| `kek-microsoft-2011.der`, `kek-microsoft-2023.der` | KEK | Sign updates of db and dbx |
| `db-windows-production-2011.der`, `db-windows-uefi-2023.der` | db | Windows |
| `db-microsoft-uefi-2011.der`, `db-microsoft-uefi-2023.der` | db | Linux distributions (shim) and other systems signed by Microsoft |
| `db-microsoft-option-rom-2023.der` | db | Firmware of expansion cards |

The certificates of 2011 are past their end date. UEFI does not check that
date, and much installation media is still signed with them.
