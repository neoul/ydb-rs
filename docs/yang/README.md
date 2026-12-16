# YANG modules

Unmodified copies of YANG modules that the project uses or tests with. `ydb/tests/standard_modules.rs`
loads them. The RFCs and other standards are in [../standards/README.md](../standards/README.md).

## Standard modules

Unmodified copies of the standards' own YANG modules, taken from the community repository
`https://github.com/YangModels/yang` (not the RFC Editor; its `standard/ietf/RFC/`
directory), commit `96d24d44daa1` (2026-12-05), retrieved 2026-12-09. Each file is named
`module@revision.yang`, as in that repository, and keeps its own copyright notice (the RFC
modules carry the Simplified BSD terms). `ydb/tests/standard_modules.rs` loads every file
here without warnings.

| File | From | Why it is here |
|---|---|---|
| `ietf-datastores@2018-02-14.yang` | RFC 8342 §7 | Datastore identities and `datastore-ref` (NMDA, phase 3) |
| `ietf-origin@2018-02-14.yang` | RFC 8342 §7 | `origin` annotation of `operational` nodes; needs `ietf-yang-metadata` |
| `ietf-yang-metadata@2016-08-05.yang` | RFC 7952 | `md:annotation`; RFC 7952 itself is not downloaded or read |
| `ietf-netconf@2011-06-01.yang` | RFC 6241 | NETCONF operations and error types (`lock`, `commit`, ...) |
| `ietf-netconf-partial-lock@2009-10-19.yang` | RFC 5717 | `partial-lock`, `partial-unlock`, `lock-id` (`uint32`). RFC 5717 gives the protocol as XML Schema; this YANG form was written for the repository, its text says "published as RFC 5717" |
| `ietf-yang-library@2019-01-04.yang` | RFC 8525 | YANG library (schema mount, `../yang-datastore-design.md`) |
| `ietf-interfaces@2018-02-20.yang` | RFC 8343 §5 | `/interfaces/interface`: `name`, `type`, `enabled`, `oper-status`, counters. The samples of `../protocol-mapping.md` use it |
| `ietf-ip@2018-02-22.yang` | RFC 8344 §4 | Augments `interface` with `ipv4` and `ipv6` (`mtu`, `address`, `neighbor`). Imports `ietf-interfaces` |
| `iana-if-type@2026-10-23.yang` | IANA (`standard/iana/` of the same repository and commit; not an RFC) | The interface type identities (`ethernetCsmacd` and others) that the `type` leaf of `ietf-interfaces` uses. This is the newest revision at the commit; the revision that RFC 7224 names is older |
| `ietf-inet-types@2013-07-15.yang`, `ietf-yang-types@2013-07-15.yang` | RFC 6991 | Imported by `ietf-netconf` and `ietf-yang-library`; RFC 6991 is not downloaded or read |

## Updating

Download into an empty directory first. Check that the `module` statement and the newest
`revision` match the file name. Keep the files unedited. A module that a kept module imports
goes in too.
