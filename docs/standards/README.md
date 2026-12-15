# Standards

Plain-text copies of the RFCs this project implements or plans to implement.
Each file is the unmodified text from the RFC Editor (the W3C page for XPath), retrieved 2026-12-08/09
(`https://www.rfc-editor.org/rfc/rfcNNNN.txt`). The copyright notice and terms
are on the first and last pages of each document. For the full list of
YANG-related standards see [../yang-standards.md](../yang-standards.md).

| File | Title | Why it is here |
|---|---|---|
| `rfc6020.txt` | YANG 1.0, a Data Modeling Language for NETCONF | YANG version 1 |
| `rfc7950.txt` | The YANG 1.1 Data Modeling Language | §8 constraints (`../schema-datastore-design.md`). YANG version 1.1; see [../yang-1.0-vs-1.1.md](../yang-1.0-vs-1.1.md) |
| `rfc7951.txt` | JSON Encoding of Data Modeled with YANG | Format of `Ydb::encode_json` / `decode_json` (`schema/json.rs`). Read: §3 to §7 in full |
| `yaml-1.2.2.html` | YAML Ain’t Markup Language (YAML™) revision 1.2.2 (`https://yaml.org/spec/1.2.2/`, retrieved 2026-12-11) | The wire format of the IPC (`../ipc-design.md`) and the language of `ydb/src/yaml.rs`. Read: §1.2, §3.2.1.3, §5.1, §6.6, §7.4.2, §7.5, start of §10.2 (JSON compatibility, key uniqueness); the rest not read |
| `rfc9254.txt` | Encoding of Data Modeled with YANG in CBOR | CBOR encoding (`schema/cbor.rs`). Read: §3, §3.3, §4.1-4.3, §6, §9.3 |
| `rfc9595.txt` | YANG SID | Where SID (`.sid`) files come from, for CBOR (RFC 9254) SIDs. Read: §2.4, §6.4.3, §6.4.4; the rest, including the `.sid` file format (§4), not read |
| `rfc9568.txt` | Virtual Router Redundancy Protocol (VRRP) Version 3 for IPv4 and IPv6 (retrieved 2026-12-15) | The name and the meaning of `preempt` of a claim (`../preempt-design.md`). Read: §3 (the paragraph on preemption), `Preempt_Mode` in §6.1, §6.4.2, §6.4.3, §8.3.2; the rest not read |
| `rfc6241.txt` | NETCONF | Datastore operations for phase 3 (`../yang-datastore-design.md`). Used by `ydb/src/yangdb.rs`. Read: §7.2 `<edit-config>`, §7.5 lock, §7.6 unlock, the `lock-denied` and `in-use` entries of Appendix A (`../any-datastore-design.md`), §8.3.1 and §8.6 candidate and validate; §8.9 XPath capability (`../protocol-mapping.md`); §1.2 layers and §4 to §4.2 messages (`../ipc-design.md`); rest not read |
| `rfc5717.txt` | NETCONF Partial Lock | Subtree locks of `Yangdb` (`../yang-datastore-design.md`). Read: §2.1, §2.2, §2.4 to §2.6; §3 (security), §4 (IANA) and the XML schema not read |
| `rfc8342.txt` | NMDA | Datastore model for phase 3. Read: §5 to §5.2, §6; §7 (the `ietf-datastores` and `ietf-origin` modules); §5.3 (operational) only skimmed |
| `gnmi-specification.md` | gRPC Network Management Interface (gNMI) 0.10.0, 2023-05-25. From `https://github.com/openconfig/reference` (`rpc/gnmi/gnmi-specification.md`, last commit of the file `ba9fb52d1456`, 2026-04-28), retrieved 2026-12-11 | How gNMI names data (`origin`, `target`, paths) and treats Get/Set, for [../architecture.md](../architecture.md). Read: §2.2.2, §2.2.2.1, §2.4.2, §2.6, §2.7, §3.3.1, §3.4 to §3.4.3; §3.4.4 to §3.4.7 (read 2026-12-12); not read: §3.5 Subscribe, §2.1, §2.3, §3.2, the extensions and path-conventions documents it links |
| `gnmi-union_replace.md` | `union_replace gNMI method` of `https://github.com/openconfig/reference` (`rpc/gnmi/gnmi-union_replace.md`, last commit of the file `84e3ed254716`, 2026-03-10), retrieved 2026-12-12 | The `union_replace` operation of gNMI `Set`, for [../yangdb-apply-design.md](../yangdb-apply-design.md). Read: all sections except the figure and the bootz and gNSI references of §7 |
| `gnmi.proto` | `gnmi.proto` of `https://github.com/openconfig/gnmi` (`proto/gnmi/gnmi.proto`, last commit of the file `5588964b559c`, 2024-04-16), retrieved 2026-12-11 | The message definitions the gNMI specification refers to. Only grepped (no `datastore` in it); not read |
| `rfc8343.txt` | A YANG Data Model for Interface Management | The interface samples of `../protocol-mapping.md`. Read: §1 to §3.1 (introduction, objectives, the tree). The module text (§5) and the other sections not read in full; `ydb/tests/standard_modules.rs` loads the module |
| `rfc8344.txt` | A YANG Data Model for IP Management | The `mtu` and `address` leaves under `ipv4` (`../protocol-mapping.md`). Read: §1, §2 (the tree). The module text (§4) and the other sections not read in full |
| `rfc8040.txt` | RESTCONF Protocol, retrieved 2026-12-13 | The path form of RESTCONF (`../path-expressions.md`) and `restconfd` (`../architecture.md`). Read: §1.2 to §1.4, §2.1, §3.4, §3.5.2, §3.5.3, §3.6, §4, §4.5 to §4.7, §4.8.1, §4.8.4, §6 to §6.3. The rest not read |
| `gnmi-path-conventions.md` | `Schema path encoding conventions for gNMI` 0.4.0 of `https://github.com/openconfig/reference` (`rpc/gnmi/gnmi-path-conventions.md`, commit `ba9fb52d1456` of the repository), retrieved 2026-12-13 | The path form of gNMI and its wildcards (`../path-expressions.md`). Read in full |
| `rfc8340.txt` | YANG Tree Diagrams | Format of `schema().tree()` |
| `rfc8525.txt` | YANG Library | Describes which modules, revisions and features a schema has (obsoletes RFC 7895); used by schema mount |
| `rfc8528.txt` | YANG Schema Mount | Schemas at positions in the data tree: `Ydb::attach` uses the jail rule of a mount |
| `xpath-1.0.html` | XML Path Language (XPath) Version 1.0, W3C Recommendation, 16 November 1999 (`https://www.w3.org/TR/1999/REC-xpath-19991116`) | The language of YANG `when` and `must` (RFC 7950 §6.4). Read: §2 location paths, §3 expressions, §4 core functions. Not read: §5 data model (XML-specific), §6 conformance |

## YANG modules (`yang/`)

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

Download into an empty directory first and check that the first lines read
`Request for Comments: NNNN` before copying here. For a YANG module check that the
`module` statement and the newest `revision` match the file name. Keep the files unedited.
