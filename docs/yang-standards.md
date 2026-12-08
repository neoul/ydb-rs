# YANG Standards Catalog

Source: <https://en.wikipedia.org/wiki/YANG> (retrieved 2026-12-08).

**Provenance.** About the first 40,000 of the page's roughly 56,000 characters were read verbatim. The rest came through a model-generated summary. Entries from that part are marked **[unverified]**. The Wikipedia page lists titles only, with no descriptions. Some long titles are shortened here; use the RFC number to look up the exact title (<https://www.rfc-editor.org/rfc/rfcNNNN>). The "Relevance to ydb-rs" notes are this project's own, not from Wikipedia.

Plain-text copies of the RFCs ydb-rs implements or plans to implement (6020, 7950,
7951, 8340, 8525, 8528) are in [`standards/`](standards/README.md). How YANG 1.0 and 1.1
differ, and what ydb-rs does about it, is in [`yang-1.0-vs-1.1.md`](yang-1.0-vs-1.1.md).

## 1. Background

- YANG ("Yet Another Next Generation") is a data modeling language for data sent over network management protocols such as NETCONF and RESTCONF. It is developed and maintained by the IETF NETMOD working group, formed in April 2008.
- YANG 1.0 is RFC 6020 (October 2010). YANG 1.1 is RFC 7950 (August 2016). The page notes that RFC 7950 does not replace RFC 6020.
- Predecessors: SNMP with SMI (based on the 1988 ASN.1), SMIv2 (RFC 2578, 2579, 2580), and SMIng (RFC 3780, 3781, published as experimental in May 2004; it did not succeed in the IETF).
- Encodings named on the page: XML, JSON, CBOR.

## 2. Language specifications and architecture

| RFC | Title | Relevance to ydb-rs |
|---|---|---|
| 6020 | YANG - A Data Modeling Language for the Network Configuration Protocol (NETCONF) | YANG 1.0 |
| 6110 | Mapping YANG to Document Schema Definition Languages and Validating NETCONF Content | |
| 7950 | The YANG 1.1 Data Modeling Language | Implementation baseline |
| 7951 | JSON Encoding of Data Modeled with YANG | Format used by `to_json` |
| 7952 | Defining and Using Metadata with YANG | |
| 8342 | Network Management Datastore Architecture (NMDA) | |
| 8525 | YANG Library (obsoletes RFC 7895) | |
| 8528 | YANG Schema Mount | |
| 8791 | YANG Data Structure Extensions | |
| 9254 | Encoding of Data Modeled with YANG in the Concise Binary Object Representation (CBOR) | |
| 9595 | YANG Schema Item iDentifier (YANG SID) | |
| 10099 | YANG Metadata Annotation for the Immutable Flag | |

## 3. Guidelines and supporting documents

| RFC | Title | Relevance to ydb-rs |
|---|---|---|
| 9907 | Guidelines for Authors and Reviewers of Documents Containing YANG Data Models (obsoletes RFC 8407) | |
| 8199 | YANG Module Classification | |
| 8340 | YANG Tree Diagrams | Related to the pyang-style `schema().tree()` output |
| 8969 | A Framework for Automating Service and Network Management with YANG | |
| 9195 | A File Format for YANG Instance Data | |
| 9890 | An Update to YANG Module Names Registration | |

## 4. Standards-track protocol specifications

The page describes these as "(partially) defined using YANG modules".

| RFC | Title |
|---|---|
| 6241 | Network Configuration Protocol (NETCONF) |
| 6243 | With-defaults Capability for NETCONF |
| 6470 | NETCONF Base Notifications |
| 8040 | RESTCONF Protocol |
| 8071 | NETCONF Call Home and RESTCONF Call Home |
| 8072 | YANG Patch Media Type |
| 8341 | Network Configuration Access Control Model (obsoletes RFC 6536) |
| 8526 | NETCONF Extensions to Support the Network Management Datastore Architecture |
| 8527 | RESTCONF Extensions to Support the Network Management Datastore Architecture |
| 8572 | Secure Zero Touch Provisioning (SZTP) |
| 8639 | Subscription to YANG Notifications |
| 8640 | Dynamic Subscription to YANG Events and Datastores over NETCONF |
| 8641 | Subscription to YANG Notifications for Datastore Updates |
| 8650 | Dynamic Subscription to YANG Events and Datastores over RESTCONF |
| 10016 | System-Defined Configuration |

## 5. Standards-track data models

### 5.1 Read verbatim

**System, hardware, management**

| RFC | Title |
|---|---|
| 6022 | YANG Module for NETCONF Monitoring |
| 7317 | A YANG Data Model for System Management |
| 7407 | A YANG Data Model for SNMP Configuration |
| 8348 | A YANG Data Model for Hardware Management |
| 8632 | A YANG Data Model for Alarm Management |
| 8808 | A YANG Data Model for Factory Default Settings |
| 8819 | YANG Module Tags |
| 9179 | A YANG Grouping for Geographic Locations |
| 9196 | YANG Modules Describing Capabilities for Systems and Datastore Update Notifications |
| 9249 | A YANG Data Model for NTP |
| 9472 | A YANG Data Model for Reporting Software Bills of Materials (SBOMs) and Vulnerability Information |
| 6643 | Translation of SMIv2 MIB Modules to YANG Modules |

**Interfaces and IP**

| RFC | Title |
|---|---|
| 7224 | IANA Interface Type YANG Module |
| 8343 | A YANG Data Model for Interface Management (obsoletes RFC 7223) |
| 8344 | A YANG Data Model for IP Management (obsoletes RFC 7277) |
| 8675 | A YANG Data Model for Tunnel Interface Types |
| 8529 | YANG Data Model for Network Instances |
| 8530 | YANG Model for Logical Network Elements |
| 9243 | A YANG Data Model for DHCPv6 Configuration |
| 9108 | YANG Types for DNS Classes and Resource Record Types |

**Routing**

| RFC | Title |
|---|---|
| 8294 | Common YANG Data Types for the Routing Area |
| 8349 | A YANG Data Model for Routing Management (NMDA Version) (obsoletes RFC 8022) |
| 8431 | A YANG Data Model for the Routing Information Base (RIB) |
| 9403 | A YANG Data Model for RIB Extensions |
| 9067 | A YANG Data Model for Routing Policy |
| 8695 | A YANG Data Model for the Routing Information Protocol (RIP) |
| 9129 | YANG Data Model for the OSPF Protocol |
| 9587 | YANG Data Model for OSPFv3 Extended Link State Advertisements (LSAs) |
| 9130 | YANG Data Model for the IS-IS Protocol |
| 9194 | A YANG Module for IS-IS Reverse Metric |
| 9314 | YANG Data Model for Bidirectional Forwarding Detection (BFD) |
| 9647 | A YANG Data Model for Babel |
| 8347 | A YANG Data Model for the Virtual Router Redundancy Protocol (VRRP) |

**MPLS, segment routing, traffic engineering, optical**

| RFC | Title |
|---|---|
| 8960 | A YANG Data Model for MPLS Base |
| 9070 | YANG Data Model for MPLS LDP |
| 9020 | YANG Data Model for Segment Routing |
| 8795 | YANG Data Model for Traffic Engineering (TE) Topologies |
| 9093 | A YANG Data Model for Layer 0 Types |
| 9094 | A YANG Data Model for Wavelength Switched Optical Networks (WSONs) |

**Multicast**

| RFC | Title |
|---|---|
| 8652 | A YANG Data Model for the Internet Group Management Protocol (IGMP) and Multicast Listener Discovery (MLD) |
| 9166 | A YANG Data Model for IGMP and MLD Snooping |
| 9398 | A YANG Data Model for IGMP and MLD Proxy Devices |
| 8916 | A YANG Data Model for the Multicast Source Discovery Protocol (MSDP) |
| 9128 | YANG Data Model for Protocol Independent Multicast (PIM) |

**Security, keys, certificates**

| RFC | Title |
|---|---|
| 8177 | YANG Data Model for Key Chains |
| 8519 | YANG Data Model for Network Access Control Lists (ACLs) |
| 8520 | Manufacturer Usage Description Specification |
| 8366 | A Voucher Artifact for Bootstrapping Protocols |
| 9061 | A YANG Data Model for IPsec Flow Protection Based on Software-Defined Networking (SDN) |
| 9348 | A YANG Data Model for IP Traffic Flow Security |
| 9640 | YANG Data Types and Groupings for Cryptography |
| 9641 | A YANG Data Model for a Truststore |
| 9642 | A YANG Data Model for a Keystore |
| 9643 | YANG Groupings for TCP Clients and TCP Servers |
| 9644 | YANG Groupings for SSH Clients and SSH Servers |
| 9645 | YANG Groupings for TLS Clients and TLS Servers |
| 9646 | Conveying a Certificate Signing Request (CSR) in a Secure Zero-Touch Provisioning (SZTP) |
| 9648 | YANG Data Model for TCP |

**VPN and services**

| RFC | Title |
|---|---|
| 8299 | YANG Data Model for L3VPN Service Delivery |
| 8466 | A YANG Data Model for Layer 2 Virtual Private Network (L2VPN) Service Delivery |
| 9181 | A Common YANG Data Model for Layer 2 and Layer 3 VPNs |
| 9291 | A YANG Network Data Model for Layer 2 VPNs |
| 9375 | A YANG Data Model for Network and VPN Service Performance Monitoring |
| 9408 | A YANG Network Data Model for Service Attachment Points (SAPs) |
| 9418 | A YANG Data Model for Service Assurance |

**Topology**

| RFC | Title |
|---|---|
| 8345 | A YANG Data Model for Network Topologies |
| 8346 | A YANG Data Model for Layer 3 Topologies |
| 8944 | A YANG Data Model for Layer 2 Network Topologies |
| 8542 | A YANG Data Model for Fabric Topology in Data-Center Networks |

**OAM, timing, measurement, other**

| RFC | Title |
|---|---|
| 8531 | Generic YANG Data Model for Connection-Oriented OAM Protocols |
| 8532 | Generic YANG Data Model for the Management of OAM Protocols That Use Connectionless Communications |
| 8533 | A YANG Data Model for Retrieval Methods for the Management of OAM Protocols That Use Connectionless Communication |
| 9617 | A YANG Data Model for In Situ Operations, Administration, and Maintenance |
| 9633 | Deterministic Networking (DetNet) YANG Data Model |
| 8575 | YANG Data Model for the Precision Time Protocol (PTP) |
| 8194 | A YANG Data Model for LMAP Measurement Agents |
| 6728 | Configuration Data Model for the IPFIX and PSAMP Protocols |
| 8512 | A YANG Module for Network Address Translation (NAT) and Network Prefix Translation (NPT) |
| 8513 | A YANG Data Model for Dual-Stack Lite (DS-Lite) |
| 8676 | YANG Modules for IPv4-in-IPv6 Address plus Port (A+P) Softwires |
| 8561 | A YANG Data Model for Microwave Radio Link |
| 9363 | A YANG Data Model for Static Context Header Compression (SCHC) |

### 5.2 [unverified] Taken from the summarized part of the page

| RFC | Title |
|---|---|
| 9656 | Title not confirmed (the summary guessed "A YANG Data Model for Microwave Topology") |
| 9684 | A YANG Data Model for Challenge-Response-Based Remote Attestation (CHARRA) Procedures Using TPMs |
| 9702 | YANG Data Model for Maximum SID Depth (MSD) Types and MPLS MSD |
| 9719 | YANG Data Model for Routing in Fat Trees (RIFT) |
| 9731 | A YANG Data Model for Virtual Network (VN) Operations |
| 9742 | A YANG Data Model for Syslog Management |
| 9826 | A YANG Data Model for the Path Computation Element Communication Protocol (PCEP) |
| 9833 | A Common YANG Data Model for Attachment Circuits |
| 9834 | YANG Data Models for Bearers and Attachment Circuits as a Service (ACaaS) |
| 9835 | A Network YANG Data Model for Attachment Circuits |
| 9836 | A YANG Data Model for Augmenting VPN Service and Network Models with Attachment Circuits |
| 9899 | Extensions to the YANG Data Model for Access Control Lists (ACLs) |
| 9902 | A YANG Data Model for IS-IS Segment Routing over the MPLS Data Plane |
| 9903 | A YANG Data Model for OSPF Segment Routing over the MPLS Data Plane |
| 9911 | Common YANG Data Types (obsoletes RFC 6991) |
| 9922 | A Common YANG Data Model for Scheduling |
| 9950 | A YANG Data Model for TACACS+ (obsoletes RFC 9105) |
| 10056 | Common YANG Data Types for Traffic Engineering (obsoletes RFC 8776) |
| 10057 | A YANG Data Model for Traffic Engineering Tunnels, Label Switched Paths, and Interfaces |
| 10064 | A YANG Data Model for the RFC 9543 Network Slice Service |
| 10065 | A YANG Data Model and RADIUS Extension for Policy-Based Network Access Control |
| 10083 | A YANG Data Model for Automatic Multicast Tunneling (AMT) |

## 6. [unverified] Experimental specifications

| RFC | Title |
|---|---|
| 6095 | Extending YANG with Language Abstractions |
| 7758 | Time Capability in NETCONF |
| 10086 | Adaptive Subscription to YANG Notifications |

## 7. [unverified] Other references

- RFC 8328: Policy-Based Management Framework for the Simplified Use of Policy Abstractions (SUPA).
- Schönwälder, Björklund, Shafer: "Network Configuration Management using NETCONF and YANG", IEEE Communications Magazine (2010).
- YANG Model Catalog: <https://yangcatalog.org>
- Implementations (not standards). Open source: clixon, goyang, jnc, libyang, pyang, pyangbind, Sysrepo, yangbuilder, yang-ide, yang-js, yangson, YANG Tools, Yang-Explorer, ydk-gen, yuma123. Closed source: confd, MasterYANG, Visual YANG Designer, yumapro.
- gNMI appears on the page only in a book title and is not part of the standards lists.
