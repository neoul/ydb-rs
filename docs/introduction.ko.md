# ydb-rs는 무엇을 하는 프로젝트인가

ydb-rs는 **네트워크 장비의 설정과 상태를 한곳에 모아 두고, management client와 장비의 프로그램을
이어 주는 중심(hub)** 을 만드는 프로젝트입니다. [libydb](https://github.com/neoul/libydb)의
개념(YAML로 다루는 계층형 data tree)을 바탕으로 Rust로 새로 작성합니다.

## 풀려는 문제

장비를 관리하는 방법은 여러 가지입니다. NETCONF client, gNMI client, RESTCONF client, CLI를 쓰는 사람이 같은
장비를 설정하고 상태를 읽습니다. 장비 안에서는 여러 프로그램(daemon)이 그 설정을 하드웨어에
적용하고 상태를 만듭니다. 이들이 서로 직접 연결되면 protocol마다, daemon마다 같은 일을 다시
해야 합니다.

ydb-rs는 가운데에 hub를 둡니다. 모두가 hub에만 연결합니다.

## 용어

**데이터와 모델**

| 용어 | 뜻 |
|---|---|
| data tree | 이름을 따라 내려가며 값을 찾는 계층형 데이터입니다. ydb-rs는 YAML로 읽고 씁니다. |
| path | data tree에서 한 위치를 가리키는 문자열입니다. 예: `/interfaces/interface[name=eth0]/enabled` |
| YANG | 데이터의 이름, 타입, 제약을 정의하는 모델 언어입니다(RFC 7950). |
| schema | YANG module의 묶음입니다. datastore의 데이터를 검사하는 데 씁니다. |
| 설정 / 상태 | 설정은 장비가 어떻게 동작해야 하는지 사람이 정한 값이고, 상태는 장비가 지금 실제로 어떤지를 나타내는 값입니다. |

**hub와 peer**

| 용어 | 뜻 |
|---|---|
| hub | 데이터를 보관하고 메시지를 전달하는 중심 process입니다(`yhub`). |
| peer | hub에 연결한 프로그램입니다. |
| provider | 어떤 path를 맡아 데이터를 쓰고 요청에 답하는 peer의 역할입니다. |
| consumer | 데이터를 읽거나 구독하고 동작을 요청하는 peer의 역할입니다. 한 peer가 두 역할을 다 가질 수 있습니다. |
| claim | provider가 "이 path는 내가 맡는다"고 hub에 알리는 선언입니다. |
| daemon | 장비 안에서 계속 실행되며 한 가지 기능(protocol 등)을 담당하는 프로그램입니다. |
| HAL | 하드웨어를 다루는 공통 interface(Hardware Abstraction Layer)입니다. |

**datastore**

| 용어 | 뜻 |
|---|---|
| datastore | hub가 이름을 붙여 보관하는 data tree 하나입니다. write permission과 schema(선택)를 가집니다. |
| write permission | `owner`는 path를 claim한 provider만 씁니다. `any`는 허용된 모든 peer가 씁니다. |
| `running` | 장비에 적용하려는 현재 설정입니다. |
| `candidate` | `running`에 넣기 전에 설정을 미리 고쳐 보는 곳입니다. |
| `operational` | 장비가 지금 실제로 사용하는 설정과 상태입니다. |
| stale | 데이터를 쓴 provider와 연결이 끊겨 더는 최신이라고 할 수 없다는 표시입니다. |

`running`, `candidate`, `operational`은 `yhub`를 시작할 때 정하는 datastore 이름의 예입니다.

**작업**

| 용어 | 뜻 |
|---|---|
| `get` | 데이터를 한 번 읽습니다. |
| `subscribe` | 현재 내용을 받고, 그 뒤의 변경을 계속 받습니다. |
| `edit` | 데이터를 쓰거나 지웁니다. 여러 변경은 모두 반영되거나 하나도 반영되지 않습니다. |
| `commit` / `discard` | `candidate`의 내용을 `running`에 반영하거나 버립니다. |
| lock | `any` datastore를 한 peer만 고칠 수 있게 잠급니다. |
| `call` | path를 맡은 provider에게 동작을 요청합니다. 예: port 재시작 |
| `event` (notification) | 일어난 일을 구독자에게 알립니다. 저장하지 않습니다. |

**management protocol**

| 용어 | 뜻 |
|---|---|
| NETCONF | XML 메시지로 장비를 설정하고 읽는 IETF 표준 protocol입니다(RFC 6241). |
| gNMI | protobuf 메시지로 장비를 설정하고 읽고 구독하는 protocol입니다(OpenConfig). |
| RESTCONF | HTTPS와 JSON/XML로 YANG data를 읽고 쓰는 IETF 표준 protocol입니다(RFC 8040). |
| CLI | 사람이 명령어를 입력해 장비를 다루는 방식입니다. |

## 목표 구조

```text
NETCONF client ──XML──────▶ netconfd ──┐
gNMI client ────protobuf──▶ gnmid ─────┤
RESTCONF client ─HTTPS─────▶ restconfd ┤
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
| `netconfd`, `gnmid`, `restconfd` | NETCONF, gNMI, RESTCONF 요청을 hub의 작업으로 바꿉니다. |
| protocol daemon | 설정을 받아 하드웨어에 적용하고, 상태와 notification을 hub에 씁니다. |
| configuration executor | hub에 직접 붙지 못하는 대상에는 설정 변경을 CLI나 shell 명령으로 바꿔 실행합니다. |
| CLI / shell | 사람이 읽고, 쓰고, 동작을 요청합니다. |

hub에 연결하는 프로그램은 모두 **peer**입니다. peer끼리는 직접 통신하지 않습니다.

## software redundancy 구조

hub는 library이므로 `netconfd`, `gnmid`, `restconfd`가 `yhub`를 안에 가질 수 있습니다.
hub 하나가 active, 나머지가 standby입니다.

```text
      NETCONF client             gNMI client            RESTCONF client
             │                        │                        │
             ▼                        ▼                        ▼
   ┌───────────────────┐    ┌───────────────────┐    ┌───────────────────┐
   │     netconfd      │    │       gnmid       │    │     restconfd     │
   │ ┌───────────────┐ │    │ ┌───────────────┐ │    │ ┌───────────────┐ │
   │ │ yhub (active) │ │    │ │ yhub(standby) │ │    │ │ yhub(standby) │ │
   │ └──┬─────▲──────┘ │    │ └──▲─────▲──────┘ │    │ └──▲─────▲──────┘ │
   └────┼─────┼────────┘    └────┼─────┼────────┘    └────┼─────┼────────┘
        │     │                  │     ┆                  │     ┆
        └─────┼──────────────────┴─────┼──────────────────┘
              │     copy (running)     ┆                        ┆
              │ connected              ┆ after failover         ┆
        ┌─────┴────────────────────────┴────────────────────────┴───┐
        │ peers: protocol daemons, executor, CLI                    │
        └─────────────────────────────┬─────────────────────────────┘
                                      ▼
                                     HAL
```

- active hub가 `running`을 각 standby hub에 복사합니다.
- active hub가 멈추면 peer는 알고 있는 다른 주소의 hub에 다시 연결합니다.
- `operational`은 복사하지 않습니다. provider가 다시 연결해 claim하고 다시 씁니다.
- 아직 설계 방향이며 만들지 않았습니다. active를 정하는 방법과, standby 쪽 daemon이 받은
  client 요청을 active hub로 보내는 방법은 정하지 않았습니다.

## 정보의 흐름

```text
                 USER / NMS  (CLI, NETCONF, gNMI, RESTCONF)
                 │          ▲                  │          ▲
          (1) SET│   (2) ok │           (7) GET│  (8) data│
                 ▼ or error │                  ▼          │
       ┌──────────────────────────────────────────────────────┐
       │                         yhub                         │
       │   running (intended)          operational (in use)   │
       └─────────┬────────────────────────────▲──────▲────────┘
                 │ (3) change                 │      │
                 │                (6) result  │      │ (6) state,
                 ├───────────▶ cmd executor ──┘      │     notification
                 │                  │                │
                 │                  │ (4) commands   │
                 │ (3) change       ▼                │
                 └───────────▶ protocol daemon ──────┘
                                    │    ▲
                       (5) configure│    │state
                                    ▼    │
                                   HAL / HW
```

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
- RESTCONF: RFC 8040

## 지금 상태

| 구분 | 내용 |
|---|---|
| 만든 것 | YAML data tree library, YANG parser와 검증, XPath(`when`, `must`), JSON·XML·CBOR 입출력, hub(`yhub`)와 peer(`ypeer`): datastore, 구독, lock, `candidate`/`commit`, 저장 |
| 설계만 한 것 | configuration executor |
| 만들지 않은 것 | `netconfd`, `gnmid`, `restconfd`, hub 이중화, authentication과 authorization, C++, Python, Go, TypeScript의 peer library (C용 `libydbx`는 있음) |

## 더 읽기

- 구조와 열린 결정: [architecture.md](architecture.md)
- 사용법: [README.md](../README.md)
- 문서 목록: [README.md](README.md)
