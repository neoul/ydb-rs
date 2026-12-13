# ydb-rs는 무엇을 하는 프로젝트인가

ydb-rs는 **네트워크 장비의 설정과 상태를 한곳에 모아 두고, 관리 client와 장비의 프로그램을
이어 주는 중심(hub)** 을 만드는 프로젝트입니다. [libydb](https://github.com/neoul/libydb)의
개념(YAML로 다루는 계층형 data tree)을 바탕으로 Rust로 새로 작성합니다.

## 풀려는 문제

장비를 관리하는 방법은 여러 가지입니다. NETCONF client, gNMI client, CLI를 쓰는 사람이 같은
장비를 설정하고 상태를 읽습니다. 장비 안에서는 여러 프로그램(daemon)이 그 설정을 하드웨어에
적용하고 상태를 만듭니다. 이들이 서로 직접 연결되면 protocol마다, daemon마다 같은 일을 다시
해야 합니다.

ydb-rs는 가운데에 hub를 둡니다. 모두가 hub에만 연결합니다.

## 목표 구조

```text
NETCONF client ──XML──────▶ netconfd ──┐
gNMI client ────protobuf──▶ gnmid ─────┤
CLI / shell 사용자 ────────────────────┤
                                       ▼
                          ┌─────────────────────────┐
                          │          yhub           │
                          │  datastore, YANG schema │
                          └──┬───────────────────┬──┘
                             │                   ▼
                             │       configuration executor
                             │                   │ CLI/shell 명령
                             ▼                   ▼
                          ┌─────────────────────────┐
                          │     protocol daemons    │
                          └────────────┬────────────┘
                                       ▼
                                   HAL / 하드웨어
```

| 구성 요소 | 하는 일 |
|---|---|
| `yhub` | 설정과 상태를 datastore에 보관합니다. YANG schema로 검사하고, 바뀐 내용을 알려 줍니다. |
| `netconfd`, `gnmid` | NETCONF와 gNMI 요청을 hub의 작업으로 바꿉니다. |
| protocol daemon | 설정을 받아 하드웨어에 적용하고, 상태와 notification을 hub에 씁니다. |
| configuration executor | hub에 직접 붙지 못하는 대상에는 설정 변경을 CLI나 shell 명령으로 바꿔 실행합니다. |
| CLI / shell | 사람이 읽고, 쓰고, 동작을 요청합니다. |

hub에 연결하는 프로그램은 모두 **peer**입니다. peer끼리는 직접 통신하지 않습니다.

## 정보의 흐름

1. 사용자가 설정을 씁니다. 설정은 `running` datastore에 들어갑니다. `candidate`에 먼저 쓰고
   `commit`할 수도 있습니다.
2. hub가 검사하고 저장한 뒤, 구독한 peer에게 변경을 알립니다.
3. daemon이 직접 받아 적용하거나, executor가 명령으로 바꿔 실행합니다.
4. daemon은 적용한 결과와 상태를 `operational` datastore에 씁니다.
5. 사용자는 `operational`을 읽거나 구독해 지금 상태를 봅니다.

설정이 성공했다는 응답은 hub가 내용을 받았다는 뜻입니다. 장비에 적용될 때까지 기다리지는
않습니다. 이 점을 어떻게 할지는 아직 정하지 않았습니다.

## 따르는 표준

- YANG: RFC 6020, RFC 7950
- datastore 구분: RFC 8342 (NMDA)
- NETCONF: RFC 6241
- gNMI: gNMI specification 0.10.0

## 지금 상태

| 구분 | 내용 |
|---|---|
| 만든 것 | YAML data tree library, YANG parser와 검증, XPath(`when`, `must`), JSON·XML·CBOR 입출력, hub(`yhub`)와 peer(`ypeer`): datastore, 구독, lock, `candidate`/`commit`, 저장 |
| 설계만 한 것 | configuration executor |
| 만들지 않은 것 | `netconfd`, `gnmid`, hub 이중화, 인증과 권한, Rust 외 언어의 peer library |

## 더 읽기

- 구조와 열린 결정: [architecture.md](architecture.md)
- 사용법: [README.md](../README.md)
- 문서 목록: [README.md](README.md)
