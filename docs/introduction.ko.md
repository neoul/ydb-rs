# ydb stack은 무엇을 하는 프로젝트인가

ydb stack은 **네트워크 장비의 설정과 상태를 한곳에 모아 두고, management client와 장비의 프로그램을
이어 주는 중심(hub)** 과 그 주변 프로그램을 만드는 프로젝트입니다. [libydb](https://github.com/neoul/libydb)의
개념(YAML로 다루는 계층형 data tree)을 바탕으로 Rust로 새로 작성합니다.

이 문서는 세 저장소에 같은 내용으로 있습니다. 고칠 때는 세 곳을 함께 고칩니다.

| 저장소 | 맡은 부분 |
|---|---|
| [ydb-stack](https://github.com/neoul/ydb-stack) | 전체 구조, 하위 저장소(git submodule) 묶음 |
| [ydb-rs](https://github.com/neoul/ydb-rs) | hub(`yhub`), peer library, `ydb`·`ypeer`·`yyang` 명령 |
| [ydb-netconf](https://github.com/neoul/ydb-netconf) | NETCONF server(`netconfd`)와 client(`netconfc`) |

## 풀려는 문제

장비를 관리하는 방법은 여러 가지입니다. NETCONF client, gNMI client, RESTCONF client, CLI를 쓰는 사람이 같은
장비를 설정하고 상태를 읽습니다. 장비 안에서는 여러 프로그램(daemon)이 그 설정을 하드웨어에
적용하고 상태를 만듭니다. 이들이 서로 직접 연결되면 protocol마다, daemon마다 같은 일을 다시
해야 합니다.

ydb stack은 가운데에 hub를 둡니다. 모두가 hub에만 연결합니다.

## 용어

**데이터와 모델**

| 용어 | 뜻 |
|---|---|
| data tree | 이름을 따라 내려가며 값을 찾는 계층형 데이터입니다. hub는 YAML로 읽고 씁니다. |
| path | data tree에서 한 위치를 가리키는 문자열입니다. 예: `/interfaces/interface[name=eth0]/enabled` |
| YANG | 데이터의 이름, 타입, 제약을 정의하는 모델 언어입니다(RFC 7950). |
| schema | YANG module의 묶음입니다. datastore의 데이터를 검사하는 데 씁니다. |
| 설정 / 상태 | 설정은 장비가 어떻게 동작해야 하는지 사람이 정한 값이고, 상태는 장비가 지금 실제로 어떤지를 나타내는 값입니다. |

**hub와 peer**

| 용어 | 뜻 |
|---|---|
| hub | 데이터를 보관하고 메시지를 전달하는 중심 process입니다(`yhub`). |
| peer | hub에 연결한 프로그램입니다. |
| owner | 어떤 path를 맡아 데이터를 쓰고 요청에 답하는 peer의 역할입니다. |
| subscriber | 데이터를 읽거나 구독하고 동작을 요청하는 peer의 역할입니다. 한 peer가 두 역할을 다 가질 수 있습니다. |
| registration | peer가 한 path에서 맡는 역할을 `register`로 hub에 알린 것입니다. role은 `owner`(그 path를 맡아 씀)와 `subscriber`(변경을 받음)입니다. |
| daemon | 장비 안에서 계속 실행되며 한 가지 기능(protocol 등)을 담당하는 프로그램입니다. |
| HAL | 하드웨어를 다루는 공통 interface(Hardware Abstraction Layer)입니다. |

**datastore**

| 용어 | 뜻 |
|---|---|
| datastore | hub가 이름을 붙여 보관하는 data tree 하나입니다. schema(선택)를 가집니다. |
| 쓰기 규칙 | state node(`config false`)는 그 path의 owner로 등록한 peer만 씁니다. configuration node(`config true`)는 허용된 모든 peer가 씁니다. |
| `running` | 장비에 적용하려는 현재 설정입니다. |
| `candidate` | `running`에 넣기 전에 설정을 미리 고쳐 보는 곳입니다. |
| `operational` | 장비가 지금 실제로 사용하는 설정과 상태입니다. |
| stale | 데이터를 쓴 owner와 연결이 끊겨 더는 최신이라고 할 수 없다는 표시입니다. |

`running`, `candidate`, `operational`은 `yhub`를 시작할 때 정하는 datastore 이름의 예입니다.

**작업**

| 용어 | 뜻 |
|---|---|
| `get` | 데이터를 한 번 읽습니다. |
| `register` | path에서 맡는 role을 알립니다. `subscriber`는 현재 내용을 받고 그 뒤의 변경을 계속 받습니다. `owner`는 그 path에 씁니다. |
| `edit` | 데이터를 쓰거나 지웁니다. 여러 변경은 모두 반영되거나 하나도 반영되지 않습니다. |
| `commit` / `discard` | `candidate`의 내용을 `running`에 반영하거나 버립니다. |
| lock | datastore를 한 peer만 고칠 수 있게 잠급니다. owner가 자기 state를 쓰는 것은 막지 않습니다. |
| `call` | path를 맡은 owner에게 동작을 요청합니다. 예: port 재시작 |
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
| storage peer (`ypeer storage`) | 설정을 file에 저장하고, hub나 daemon이 다시 시작하면 되돌려 넣습니다. hub는 저장하지 않습니다. |
| `netconfd`, `gnmid`, `restconfd` | NETCONF, gNMI, RESTCONF 요청을 hub의 작업으로 바꿉니다. |
| protocol daemon | 설정을 받아 하드웨어에 적용하고, 상태와 notification을 hub에 씁니다. |
| configuration executor | hub에 직접 붙지 못하는 대상에는 설정 변경을 CLI나 shell 명령으로 바꿔 실행합니다. |
| CLI / shell | 사람이 읽고, 쓰고, 동작을 요청합니다. |

hub에 연결하는 프로그램은 모두 **peer**입니다. peer끼리는 직접 통신하지 않습니다.

## software redundancy 구조

hub는 library이므로 `netconfd`, `gnmid`, `restconfd`가 hub를 안에 가질 수 있습니다.
그중 하나의 hub가 active이고, 나머지 daemon은 그 hub의 peer(standby)입니다.

```text
   NETCONF client          gNMI client
         │                      │
┌────────▼─────────┐   ┌────────▼─────────┐
│ netconfd         │   │ gnmid            │
│  frontend ─Peer──┼─┐ │  frontend ─Peer──┼─┐
│  hub (active) ◄──┼─┤ │  hub (off)       │ │
└──────────────────┘ │ └──────────────────┘ │
         ▲           └──────────┬───────────┘
         │      one address     │
         └──────────────────────┘
         ▲
         │ 다른 peer: HAL daemon, executor, CLI
```

- frontend는 active일 때도 `Peer`로 hub에 접속합니다. 그래서 standby daemon은 client 요청을
  다른 peer와 같은 방법으로 active hub에 보냅니다.
- active는 lock file(`flock`)로 정합니다. active가 멈추면 standby 하나가 lock을 얻어 hub를
  시작하고, storage peer가 저장한 `running`을 되돌려 넣습니다.
- `operational`은 복사하지 않습니다. owner가 다시 연결하면 hub가 owner에게 지금 데이터를 받아 채웁니다.
- 아직 제안이며 만들지 않았습니다. 자세한 내용과 열린 항목은
  [redundancy-design.md](https://github.com/neoul/ydb-rs/blob/main/docs/redundancy-design.md)에 있습니다.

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
2. hub가 검사하고 datastore에 반영한 뒤, 구독한 peer에게 변경을 알립니다.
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

| 저장소 | 만든 것 | 설계만 한 것 | 만들지 않은 것 |
|---|---|---|---|
| ydb-rs | YAML data tree library, YANG parser와 검증, XPath(`when`, `must`), JSON·XML·CBOR 입출력, hub(`yhub`)와 peer(`ypeer`): datastore, 구독, lock, `candidate`/`commit`, 설정을 저장하는 peer(`ypeer storage`) | configuration executor, hub 이중화 | authentication과 authorization |
| ydb-netconf | Cargo workspace와 빈 crate(`netconfd`, `netconfc` 등) | 구조, SSH 처리, YANG을 받는 방법 | NETCONF protocol 처리 |
| (없음) | | | `gnmid`, `restconfd` |

## 더 읽기

- 구조와 열린 결정: [architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md)
- 사용법: [ydb-rs README.md](https://github.com/neoul/ydb-rs/blob/main/README.md)
- 문서 목록: [ydb-stack](https://github.com/neoul/ydb-stack/blob/main/docs/README.md),
  [ydb-rs](https://github.com/neoul/ydb-rs/blob/main/docs/README.md),
  [ydb-netconf](https://github.com/neoul/ydb-netconf/blob/main/docs/README.md)
