# YANG modules

Unmodified copies of YANG modules that the project uses or tests with. `ydb/tests/standard_modules.rs`
loads them. The RFCs and other standards are in [../standards/README.md](../standards/README.md).

Some files are copied in ydb-netconf, because it implements the same standard. The copies are
byte-for-byte the same, and the checks of ydb-stack compare them. Keep them the same when you
change a file here.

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
| `ietf-yang-metadata@2016-08-05.yang` | RFC 7952 | `md:annotation` (`../yang-datastore-design.md`) |
| `ietf-yang-structure-ext@2020-06-17.yang` | RFC 8791 §4, taken from `../standards/rfc8791.txt` (page breaks and the 3-space indent removed) | `sx:structure` and `sx:augment-structure` |
| `ietf-restconf@2017-01-26.yang` | RFC 8040 §8, taken from `../standards/rfc8040.txt` (page breaks and the 3-space indent removed) | `rc:yang-data` |
| `ietf-netconf@2011-06-01.yang` | RFC 6241 | NETCONF operations and error types (`lock`, `commit`, ...) |
| `ietf-netconf-partial-lock@2009-10-19.yang` | RFC 5717 | `partial-lock`, `partial-unlock`, `lock-id` (`uint32`). RFC 5717 gives the protocol as XML Schema; this YANG form was written for the repository, its text says "published as RFC 5717" |
| `ietf-yang-library@2019-01-04.yang` | RFC 8525 | YANG library (schema mount, `../yang-datastore-design.md`) |
| `ietf-interfaces@2018-02-20.yang` | RFC 8343 §5 | `/interfaces/interface`: `name`, `type`, `enabled`, `oper-status`, counters. The samples of `https://github.com/neoul/ydb-netconf/blob/main/docs/protocol-mapping.md` use it |
| `ietf-ip@2018-02-22.yang` | RFC 8344 §4 | Augments `interface` with `ipv4` and `ipv6` (`mtu`, `address`, `neighbor`). Imports `ietf-interfaces` |
| `iana-if-type@2026-10-23.yang` | IANA (`standard/iana/` of the same repository and commit; not an RFC) | The interface type identities (`ethernetCsmacd` and others) that the `type` leaf of `ietf-interfaces` uses. This is the newest revision at the commit; the revision that RFC 7224 names is older |
| `ietf-inet-types@2013-07-15.yang`, `ietf-yang-types@2013-07-15.yang` | RFC 6991 | Imported by `ietf-netconf` and `ietf-yang-library`; RFC 6991 is not downloaded or read |

### Modules for the Broadband Forum modules

The modules below are here because a module of `bbf/` imports them, directly or through
another module of this table. They come from the same repository and commit as the modules
above (`standard/ietf/RFC/`, `standard/iana/` and `standard/ieee/published/`), retrieved
2026-12-16. The IEEE files of that repository have no revision in their names. Here they
have the name `module@revision.yang` of the newest `revision` statement. The RFCs are not
downloaded or read.

| File | From |
|---|---|
| `iana-crypt-hash@2014-08-06.yang`, `ietf-system@2014-08-06.yang` | RFC 7317 |
| `iana-hardware@2018-03-13.yang`, `ietf-hardware@2018-03-13.yang`, `ietf-hardware-state@2018-03-13.yang` | RFC 8348 |
| `ietf-alarms@2022-06-06.yang` | RFC 8632, with RFC Errata 6866 (the newest revision at the commit) |
| `ietf-crypto-types@2024-10-10.yang` | RFC 9640 |
| `ietf-truststore@2024-10-10.yang` | RFC 9641 |
| `ietf-keystore@2024-10-10.yang` | RFC 9642 |
| `ietf-tcp-client@2024-10-10.yang`, `ietf-tcp-server@2024-10-10.yang`, `ietf-tcp-common@2024-10-10.yang` | RFC 9643 |
| `ietf-tls-client@2024-10-10.yang`, `ietf-tls-server@2024-10-10.yang`, `ietf-tls-common@2024-10-10.yang` | RFC 9645 |
| `iana-tls-cipher-suite-algs@2024-10-16.yang` | IANA (`standard/iana/`), registry of RFC 9645 |
| `ietf-ethertypes@2019-03-04.yang`, `ietf-packet-fields@2019-03-04.yang` | RFC 8519 |
| `ietf-netconf-acm@2018-02-14.yang` | RFC 8341 |
| `ietf-network@2018-02-26.yang`, `ietf-network-topology@2018-02-26.yang` | RFC 8345 |
| `ietf-yang-schema-mount@2019-01-14.yang` | RFC 8528 |
| `ieee802-types@2023-10-22.yang`, `ieee802-dot1q-types@2023-10-26.yang` | IEEE Std 802 and 802.1Q (`standard/ieee/published/`) |
| `ieee802-dot1q-cfm@2022-01-19.yang`, `ieee802-dot1q-cfm-types@2022-10-29.yang` | IEEE Std 802.1Q-2022, connectivity fault management |
| `ieee802-dot1x@2020-02-18.yang`, `ieee802-dot1x-types@2020-02-18.yang` | IEEE Std 802.1X (the files give no reference) |

## Broadband Forum modules (`bbf/`)

The YANG modules of the Broadband Forum, from `https://github.com/BroadbandForum/yang`
(directory `standard/`), commit `0b77ca6a9d90` (2026-11-25, "TR-474 Issue 1"), retrieved
2026-12-16. The owner asked for them. There are 411 modules and submodules. They cover xPON
(G-PON, XGS-PON, NG-PON2), vOMCI, DSL, G.fast, G.hn, Ethernet, QoS and hardware.

The repository keeps the files in five directories (`application`, `common`, `equipment`,
`interface`, `networking`) and names them without a revision. Here they are in one directory,
with the name `module@revision.yang` of the newest `revision` statement. The text of each
file is not changed. `bbf/LICENSE` is the license of the repository (BSD 3-Clause). Each file
also has its own copyright notice.

`ydb/tests/standard_modules.rs` loads each module with `docs/yang/` and `docs/yang/bbf/` on
the search path, and validates data of a G-PON channel termination. The modules load without
warnings.

## Missing modules

- `itut-eth-oam` (ITU-T G.8052.1) is not in the YangModels or the Broadband Forum
  repositories. The ITU-T pages give the text of the Recommendation, not the module. Thus
  `bbf/bbf-eth-oam-interfaces@2024-11-11.yang`, which imports it, does not load.

## Updating

Download into an empty directory first. Check that the `module` statement and the newest
`revision` match the file name. Keep the files unedited. A module that a kept module imports
goes in too.
