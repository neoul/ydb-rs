# Standards

Plain-text copies of the RFCs this project implements or plans to implement.
Each file is the unmodified text from the RFC Editor (the W3C page for XPath), retrieved 2026-12-08/09
(`https://www.rfc-editor.org/rfc/rfcNNNN.txt`). The copyright notice and terms
are on the first and last pages of each document. For the full list of
YANG-related standards see [../yang-standards.md](../yang-standards.md).

Some files are copied in ydb-netconf, because it implements the same standard. The copies are
byte-for-byte the same, and the checks of ydb-stack compare them. Keep them the same when you
change a file here.

| File | Title | Why it is here |
|---|---|---|
| `rfc6020.txt` | YANG 1.0, a Data Modeling Language for NETCONF | YANG version 1 |
| `rfc7950.txt` | The YANG 1.1 Data Modeling Language | §8 constraints (`../schema-datastore-design.md`). YANG version 1.1; see [../yang-1.0-vs-1.1.md](../yang-1.0-vs-1.1.md) |
| `rfc7951.txt` | JSON Encoding of Data Modeled with YANG | Format of `Ydb::encode_json` / `decode_json` (`schema/json.rs`). Read: §3 to §7 in full |
| `rfc7952.txt` | Defining and Using Metadata with YANG, retrieved 2026-12-16 | `md:annotation` (`../yang-datastore-design.md`), and `operation` of `<edit-config>` as an annotation (`../edit-tree-design.md`). Read: §1, §3, §4, §5. Not read: §2, §6 (DSDL), §7 (the module is in `../yang/`), §8, §9 |
| `yaml-1.2.2.html` | YAML Ain’t Markup Language (YAML™) revision 1.2.2 (`https://yaml.org/spec/1.2.2/`, retrieved 2026-12-11) | The wire format of the IPC (`../ipc-design.md`) and the language of `ydb/src/yaml.rs`. Read: §1.2, §3.2.1.3, §5.1, §6.6, §7.4.2, §7.5, start of §10.2 (JSON compatibility, key uniqueness); the rest not read |
| `rfc9254.txt` | Encoding of Data Modeled with YANG in CBOR | CBOR encoding (`schema/cbor.rs`). Read: §3, §3.3, §4.1-4.3, §6, §9.3 |
| `rfc9595.txt` | YANG SID | Where SID (`.sid`) files come from, for CBOR (RFC 9254) SIDs. Read: §2.4, §6.4.3, §6.4.4; the rest, including the `.sid` file format (§4), not read |
| `rfc9568.txt` | Virtual Router Redundancy Protocol (VRRP) Version 3 for IPv4 and IPv6 (retrieved 2026-12-15) | Background for the rule that a peer of a group that comes back waits (`../write-rule-design.md`): `Preempt_Mode` false of VRRP has the same result. Read: §3 (the paragraph on preemption), `Preempt_Mode` in §6.1, §6.4.2, §6.4.3, §8.3.2; the rest not read |
| `rfc6022.txt` | YANG Module for NETCONF Monitoring | `get_module` gives the text that `<get-schema>` needs (`../yang-library-design.md`). Read: §2.1.3, §3.1. Not read: the other sections |
| `rfc6241.txt` | NETCONF | Datastore operations for phase 3 (`../yang-datastore-design.md`). Used by `ydb/src/yangdb.rs`. Read: §7.2 `<edit-config>`, §7.5 lock, §7.6 unlock, the `lock-denied` and `in-use` entries of Appendix A (`../lock-design.md`), §8.3.1 and §8.6 candidate and validate; §8.9 XPath capability (`https://github.com/neoul/ydb-netconf/blob/main/docs/protocol-mapping.md`); §1.2 layers and §4 to §4.2 messages (`../ipc-design.md`); rest not read |
| `rfc5717.txt` | NETCONF Partial Lock | Subtree locks of `Yangdb` (`../yang-datastore-design.md`). Read: §2.1, §2.2, §2.4 to §2.6; §3 (security), §4 (IANA) and the XML schema not read |
| `rfc8342.txt` | NMDA | Datastore model for phase 3. Read: §5 to §5.2, §6; §7 (the `ietf-datastores` and `ietf-origin` modules); §5.3 (operational) only skimmed |
| `gnmi-specification.md` | gRPC Network Management Interface (gNMI) 0.10.0, 2023-05-25. From `https://github.com/openconfig/reference` (`rpc/gnmi/gnmi-specification.md`, last commit of the file `ba9fb52d1456`, 2026-04-28), retrieved 2026-12-11 | How gNMI names data (`origin`, `target`, paths) and treats Get/Set, for [../datastores.md](../datastores.md). Read: §2.2.2, §2.2.2.1, §2.4.2, §2.6, §2.7, §3.3.1, §3.4 to §3.4.3; §3.4.4 to §3.4.7 (read 2026-12-12); not read: §3.5 Subscribe, §2.1, §2.3, §3.2, the extensions and path-conventions documents it links |
| `gnmi-union_replace.md` | `union_replace gNMI method` of `https://github.com/openconfig/reference` (`rpc/gnmi/gnmi-union_replace.md`, last commit of the file `84e3ed254716`, 2026-03-10), retrieved 2026-12-12 | The `union_replace` operation of gNMI `Set`, for [../yangdb-apply-design.md](../yangdb-apply-design.md). Read: all sections except the figure and the bootz and gNSI references of §7 |
| `gnmi.proto` | `gnmi.proto` of `https://github.com/openconfig/gnmi` (`proto/gnmi/gnmi.proto`, last commit of the file `5588964b559c`, 2024-04-16), retrieved 2026-12-11 | The message definitions the gNMI specification refers to. Only grepped (no `datastore` in it); not read |
| `rfc8343.txt` | A YANG Data Model for Interface Management | The interface samples of `https://github.com/neoul/ydb-netconf/blob/main/docs/protocol-mapping.md`. Read: §1 to §3.1 (introduction, objectives, the tree). The module text (§5) and the other sections not read in full; `ydb/tests/standard_modules.rs` loads the module |
| `rfc8344.txt` | A YANG Data Model for IP Management | The `mtu` and `address` leaves under `ipv4` (`https://github.com/neoul/ydb-netconf/blob/main/docs/protocol-mapping.md`). Read: §1, §2 (the tree). The module text (§4) and the other sections not read in full |
| `rfc8040.txt` | RESTCONF Protocol, retrieved 2026-12-13 | The path form of RESTCONF (`../path-expressions.md`) and `restconfd` (`https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md`). Read: §1.2 to §1.4, §2.1, §3.4, §3.5.2, §3.5.3, §3.6, §4, §4.5 to §4.7, §4.8.1, §4.8.4, §6 to §6.3, and the `yang-data` extension of §8 (read 2026-12-16). The rest not read |
| `gnmi-path-conventions.md` | `Schema path encoding conventions for gNMI` 0.4.0 of `https://github.com/openconfig/reference` (`rpc/gnmi/gnmi-path-conventions.md`, commit `ba9fb52d1456` of the repository), retrieved 2026-12-13 | The path form of gNMI and its wildcards (`../path-expressions.md`). Read in full |
| `rfc8340.txt` | YANG Tree Diagrams | Format of `schema().tree()` |
| `rfc8525.txt` | YANG Library | Describes which modules, revisions and features a schema has (obsoletes RFC 7895); used by schema mount |
| `rfc8528.txt` | YANG Schema Mount | Schemas at positions in the data tree: `Ydb::attach` uses the jail rule of a mount |
| `rfc8791.txt` | YANG Data Structure Extensions, retrieved 2026-12-16 | `sx:structure` and `sx:augment-structure`, which update the `yang-data` extension of RFC 8040 §8 (`../yang-datastore-design.md`). Read: §2, §3, §4. Not read: §1, §5, §6 |
| `xpath-1.0.html` | XML Path Language (XPath) Version 1.0, W3C Recommendation, 16 November 1999 (`https://www.w3.org/TR/1999/REC-xpath-19991116`) | The language of YANG `when` and `must` (RFC 7950 §6.4). Read: §2 location paths, §3 expressions, §4 core functions. Not read: §5 data model (XML-specific), §6 conformance |

## YANG modules

The YANG modules are in [../yang/README.md](../yang/README.md).

## Updating

Download into an empty directory first and check that the first lines read
`Request for Comments: NNNN` before copying here. Keep the files unedited.
