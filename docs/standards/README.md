# Standards

Plain-text copies of the RFCs this project implements or plans to implement.
Each file is the unmodified text from the RFC Editor (the W3C page for XPath), retrieved 2026-12-08/09
(`https://www.rfc-editor.org/rfc/rfcNNNN.txt`). The copyright notice and terms
are on the first and last pages of each document. For the full list of
YANG-related standards see [../yang-standards.md](../yang-standards.md).

| File | Title | Why it is here |
|---|---|---|
| `rfc6020.txt` | YANG 1.0, a Data Modeling Language for NETCONF | YANG version 1 |
| `rfc7950.txt` | The YANG 1.1 Data Modeling Language | YANG version 1.1; see [../yang-1.0-vs-1.1.md](../yang-1.0-vs-1.1.md) |
| `rfc7951.txt` | JSON Encoding of Data Modeled with YANG | Format of `Ydb::encode_json` / `decode_json` (`schema/json.rs`). Read: §3 to §7 in full |
| `rfc9254.txt` | Encoding of Data Modeled with YANG in CBOR | CBOR encoding (`schema/cbor.rs`). Read: §3, §3.3, §4.1-4.3, §6, §9.3 |
| `rfc6241.txt` | NETCONF | Datastore operations for phase 3 (`../plan-yang-datastore.md`). Used by `ydb/src/store.rs`. Read: §7.5 lock, §8.3.1 candidate; rest not read |
| `rfc5717.txt` | NETCONF Partial Lock | Subtree locks of `Datastores` (`../plan-yang-datastore.md`). Read: §2.1, §2.2, §2.4 to §2.6; §3 (security), §4 (IANA) and the XML schema not read |
| `rfc8342.txt` | NMDA | Datastore model for phase 3. Read: §5 to §5.2, §6; §7 (the `ietf-datastores` and `ietf-origin` modules); §5.3 (operational) only skimmed |
| `rfc8340.txt` | YANG Tree Diagrams | Format of `schema().tree()` |
| `rfc8525.txt` | YANG Library | Describes which modules, revisions and features a schema has (obsoletes RFC 7895); used by schema mount |
| `rfc8528.txt` | YANG Schema Mount | Planned: attach schemas at positions in the data tree |
| `xpath-1.0.html` | XML Path Language (XPath) Version 1.0, W3C Recommendation, 16 November 1999 (`https://www.w3.org/TR/1999/REC-xpath-19991116`) | The language of YANG `when` and `must` (RFC 7950 §6.4). Read: §2 location paths, §3 expressions, §4 core functions. Not read: §5 data model (XML-specific), §6 conformance |

## Updating

Download into an empty directory first and check that the first lines read
`Request for Comments: NNNN` before copying here. Keep the files unedited.
