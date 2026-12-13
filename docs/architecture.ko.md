# 구조: 관리 protocol과 장치 사이의 ydb hub

이 문서는 [architecture.md](architecture.md)의 한글판입니다. 영문이 기준입니다. 그림 안의 글자는 정렬을 위해 영문 그대로 둡니다.

상태: owner가 정한 목표 구조 (2026-12-13). hub와 datastore는 구현되어 있습니다. protocol daemon, config 실행기, 다른 언어용 peer library는 아직 없습니다.

"instance"라는 말은 쓰지 않습니다. hub는 datastore를 가집니다. datastore에는 이름, 쓰기 권한, 선택적인 schema가 있습니다 (5절). 모든 program은 **peer**로 hub에 접속합니다. IPC는 [ipc-design.md](ipc-design.md)에 있습니다. 내용 변경은 `edit` operation입니다. `call`은 path의 소유자에게 어떤 일을 요청합니다.

## 1. 전체 그림

```text
NETCONF client ──XML──────▶ netconfd ──┐
gNMI client ────protobuf──▶ gnmid ─────┤
CLI or shell user ─────────────────────┤
                                       │
                          ┌────────────▼────────────┐
                          │          yhub           │
                          │ datastores, YANG schema │
                          └──┬───────────────────┬──┘
                             │                   │
                             │                   ▼
                             │       configuration executor
                             │       (CLI and shell peer)
                             │                   │ commands
                             │                   ▼
                             │          system interfaces
                             │                   │
                             ▼                   ▼
                          ┌─────────────────────────┐
                          │     protocol daemons    │
                          └────────────┬────────────┘
                                       ▼
                                      HAL
```

- `netconfd`와 `gnmid`는 hub의 peer입니다. 이중화를 위해 스스로 hub가 될 수도 있습니다 (6절).
- 각 protocol daemon은 자신의 상태와 notification을 정의하고, peer(`ypeer` 또는 peer library)로 전달합니다 (owner, 2026-12-13).
- protocol daemon이 설정을 받는 길은 두 가지입니다. peer로서 hub에서 직접 읽거나, config 실행기가 hub의 data로 CLI/shell 명령을 만들어 system interface로 실행하고 명령마다 결과를 받습니다.
- CLI나 shell 사용자도 peer입니다. 예: `ypeer`.
- peer끼리는 직접 통신하지 않습니다.

## 2. 역할

peer는 `hello` 메시지에 자신의 역할을 적습니다. "subscriber"는 세 번째 역할이 아닙니다. 구독을 가진 consumer입니다.

| 역할 | hub에서 하는 일 | 예 |
|---|---|---|
| provider | path를 claim하고 그 path의 유일한 작성자가 됨. 자신에게 온 `call`에 답함 | protocol daemon (상태, notification), 실행기 (결과) |
| consumer | 읽기, 구독, `any` datastore 쓰기, `call` 보내기 | `netconfd`, `gnmid`, `ypeer`, daemon과 실행기 (설정) |

## 3. 구성 요소

| 구성 요소 | 하는 일 | 상태 |
|---|---|---|
| hub (`yhub`, 또는 daemon 안의 library) | datastore, schema 검사, claim, 구독, lock, `candidate`와 `commit`, `call` 전달, data 저장 | 구현됨. 이중화는 없음 |
| `netconfd` | NETCONF server (RFC 6241). session 관리, NETCONF 작업을 hub 작업으로 변환 (5.3절) | 없음 |
| `gnmid` | gNMI server. `Get`, `Set`, `Subscribe` 변환 (5.3절) | 없음 |
| protocol daemon | 설정 적용, 상태 쓰기, notification 송수신 | 없음 |
| C 등 다른 언어의 peer library | daemon이 접속할 때 사용 | 없음. Rust `Peer`만 있음 |
| config 실행기 | 설정 변경을 (XPath나 ydb path로부터) 명령으로 만들어 실행하고 결과를 기록 | 없음 ([executor-design.md](executor-design.md)) |
| CLI와 shell | 사용자가 읽기, 쓰기, `call` | `ypeer`가 있음 |

## 4. data 흐름

### 4.1 읽기

peer는 datastore의 설정과 상태를 `get`(한 번) 또는 `subscribe`(현재 내용, `synced`, 이후 변경)로 읽습니다. 무엇을 읽을지는 datastore 이름으로 고릅니다. provider가 사라지면 hub가 그 data를 stale로 표시하거나 지우므로, 읽는 쪽은 살아 있는 data와 죽은 data를 구별할 수 있습니다.

### 4.2 적용

```text
client        netconfd/gnmid        yhub          daemon / executor       system
  │  edit-config  │                  │                    │                  │
  │  or Set       │                  │                    │                  │
  ├──────────────▶│  edit candidate, │                    │                  │
  │               │  commit          │                    │                  │
  │               ├─────────────────▶│                    │                  │
  │               │  ok or error     │                    │                  │
  │  ok or        │◀─────────────────┤                    │                  │
  │  rpc-error    │                  │  change of running │                  │
  │◀──────────────┤                  ├───────────────────▶│  apply,          │
  │               │                  │                    │  run commands    │
  │               │                  │                    ├─────────────────▶│
  │               │                  │                    │  result          │
  │               │                  │  write operational │◀─────────────────┤
  │               │                  │◀───────────────────┤                  │
```

daemon은 자신의 설정을 적용하고 상태를 씁니다. 실행기는 접속할 수 없는 program을 대신해 명령을 실행하고 명령마다 결과를 씁니다. client는 `candidate` 없이 `running`을 바로 `edit`할 수도 있습니다.

`running`은 의도한 설정을 담습니다. system이 실제로 적용한 것은 `operational`만 보여 줍니다 (RFC 8342 §5). `running`의 `commit`이나 `edit`는 hub가 새 내용을 가지면 성공입니다. daemon이나 실행기를 기다리지 않습니다. 이 점은 O3에서 다룹니다.

실행기가 하는 일의 예 (Cisco 형식 CLI, 제안 단계, [executor-design.md](executor-design.md)):

```text
change of running:  /interfaces/interface[name=eth0]/enabled = false

configure terminal
 interface eth0
  shutdown
 end
```

`enabled = true`는 `no shutdown`이 됩니다.

### 4.3 쓰기

1. **설정.** `netconfd`, `gnmid`, 사용자가 `candidate`나 `running`을 `edit`로 씁니다. hub가 schema를 검사하고, lock을 지키고, 구독자에게 알립니다 ([candidate-design.md](candidate-design.md)).
2. **상태.** provider가 `operational`에서 claim한 path를 씁니다.
3. **동작 요청.** `call`은 path의 소유자에게 일을 요청합니다. 예: "3번 port reset". `running`의 내용은 그대로입니다.
4. **Notification.** provider가 `event`를 보내면 hub가 구독자에게 전달합니다.

### 4.4 정보의 lifecycle

```text
                        USER / NMS  (CLI, NETCONF, gNMI)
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

| 단계 | 일어나는 일 |
|---|---|
| 1, 2 | client가 `running`을 직접, 또는 `candidate`와 `commit`으로 씁니다. 응답은 hub가 그 내용을 가졌는지를 알려 줍니다. |
| 3 | hub가 구독자에게 변경을 알립니다. |
| 4 | hub에서 설정을 직접 읽지 않는 daemon은 실행기가 명령을 실행해 설정합니다. 직접 읽는 daemon은 3단계를 스스로 받습니다. |
| 5 | daemon이 HAL이나 hardware를 설정합니다. |
| 6 | daemon이 `operational`에 상태를 씁니다. 실행기는 명령마다 결과를 씁니다. |
| 7, 8 | client가 `operational`을 읽습니다. hub는 가지고 있는 data로 답하며, 그 순간 daemon에게 묻지 않습니다. |

client는 구독할 수도 있습니다. 그러면 새 `GET` 없이 변경과 notification을 받습니다.

## 5. Datastore

### 5.1 gNMI와 NETCONF의 방식

gNMI 0.10.0 ([gnmi-specification.md](standards/gnmi-specification.md)). 읽은 절: §2.2.2, §2.2.2.1, §2.4.2, §2.6, §2.7, §3.3.1, §3.4~§3.4.3. 읽지 않은 것: §3.5 Subscribe, extensions 문서, path-conventions 문서, `union_replace` 문서.

- gNMI에는 datastore가 없습니다. 규격에 그 말이 나오지 않습니다. `Get`은 하나의 data tree에 `type` filter(`CONFIG`, `STATE`, `OPERATIONAL`)를 겁니다 (§3.3.1). candidate와 commit은 기본 protocol에 없습니다.
- `Path`에는 `origin`, `elem` 목록, `target`이 있습니다. `origin`은 path의 schema를 가리킵니다. `<origin, path>`가 node를 식별합니다 (§2.7). `origin`은 element 목록의 일부가 아닙니다. CLI origin은 CLI 글자를 `Update`의 값으로 나릅니다 (§2.7.1).
- 여러 origin을 쓰는 `Set`은 하나의 transaction입니다 (§2.7.4).
- `target`은 장치를 가리킵니다. `prefix`에만 있고 저장되지 않습니다 (§2.2.2.1). datastore가 아니라 hub의 식별자에 해당합니다.
- path는 절대 경로입니다. root는 빈 element 목록입니다. 읽기는 path 아래 전부를 포함합니다. 쓰기는 재귀하지 않습니다 (§2.4.2).

NMDA를 쓰는 NETCONF (RFC 6241, RFC 8342).

- 작업이 parameter로 datastore를 고릅니다. datastore는 data path의 일부가 아닙니다. 예: `<get-config>`의 `<source>`, `<edit-config>`의 `<target>`. 이름 있는 datastore는 `<running>`, `<candidate>`, `<startup>`, `<intended>`, `<operational>`입니다 (RFC 8342 §5).
- conventional 설정 datastore들은 schema가 하나입니다. 서로 data를 옮길 수 있습니다 (§5.1).
- `<operational>`은 읽기 전용이며 `config true`와 `config false` node를 모두 담습니다 (§5.3).

두 표준 모두 "어느 tree인가"를 schema path 옆에 따로 둡니다. path 안에 이름을 넣지 않습니다. RFC 8526과 RFC 8527은 읽지 않았습니다.

### 5.2 Datastore와 설정

hub에는 data 저장소의 개념이 하나, datastore입니다. 메시지는 `datastore` field로 고릅니다. path는 순수한 YANG path입니다. 두 표준을 따른 것으로, 이 field는 NETCONF의 datastore parameter와 gNMI의 `origin`에 해당하는 자리를 맡습니다 (5.1절).

```yaml
type: request
op: edit
datastore: operational
edits:
  - {op: merge, path: "/interfaces/interface[name=eth0]/oper-status", payload: up}
```

datastore의 설정은 hub가 시작할 때 읽습니다. 목록은 [ipc-design.md](ipc-design.md)의 "Datastore settings"에 있습니다: `write_permission`, `schema`, `validate`, `persist`, `content`, `config_from`, `commit_to`, `message_defaults`. schema는 YANG module의 이름 붙은 묶음입니다. `intended`는 datastore가 아니며 `running`을 씁니다.

예:

```
yhub --schema device=ietf-interfaces.yang,ietf-ip.yang --yang-path /usr/share/yang \
     -D running:schema=device,write_permission=any,content=config,persist=/var/ydb/running \
     -D candidate:schema=device,write_permission=any,content=config,commit_to=running \
     -D operational:schema=device,config_from=running
```

### 쓰기 권한

쓰기 권한은 누가 내용을 바꿀 수 있는지를 정합니다. `owner` datastore에서는 path를 소유한 peer, 즉 그 data를 만드는 program만 씁니다. `any` datastore에서는 허용된 peer 누구나, 즉 장치를 관리하는 사용자나 client가 씁니다.

| | `owner` | `any` |
|---|---|---|
| 누가 쓰나 | claim으로 path를 소유한 peer | 허용된 모든 peer |
| 충돌 처리 | claim과 우선순위 | lock |
| 변경 | `edit`: 전부 반영되거나 전부 안 됨 | 같음 |
| 검사 | `syntax` (기본값) | `full` YANG 검사 (기본값) |
| 작성자가 사라지면 | data를 stale 표시하거나 삭제 (`on_lost`) | 아무 일 없음. data 유지 |
| disk 저장 | `persist` 설정 시 | `persist` 설정 시 |
| standby 복제 | 안 함. 전환 후 provider가 다시 씀 | 저장되면 함 |

`call`은 datastore와 path로 갑니다. `owner` datastore에서는 hub가 그 path를 claim한 peer에게 전달하며, 시간 제한과 `no_owner`, `owner_lost`, `timeout` 오류가 있습니다. `any` datastore의 `commit`이나 `lock` 같은 작업은 hub가 직접 답합니다.

예: `operational`은 `owner`입니다. interface daemon이 `/interfaces/interface[name=eth0]/state`를 claim하고 `oper-status: up`을 씁니다. `netconfd`는 거기에 쓸 수 없습니다. daemon이 멈추면 값은 stale로 표시됩니다. `running`은 `any`입니다. NETCONF 사용자가 `edit-config`로 `enabled: false`를 씁니다. 사용자 A가 lock을 잡으면 B는 쓸 수 없습니다. 검사가 실패하면 아무것도 바뀌지 않습니다. 장치는 재시작 후에도 `running`을 유지해야 하므로 저장합니다.

### 5.3 protocol 작업의 대응 (제안)

datastore 이름은 예입니다.

| client 작업 | hub 작업 |
|---|---|
| NETCONF `<get-config>` (source `running`, `candidate`, `startup`) | 해당 datastore `get`. subtree filter는 path가 됩니다. |
| NETCONF `<get>` (설정과 상태, RFC 6241) | `running`과 `operational`에서 `get`. `netconfd`가 합칩니다. |
| NETCONF `<get-data>` (`operational`) | `operational` `get` (RFC 8526은 읽지 않음) |
| NETCONF `<edit-config>` (target `running`, `candidate`) | 해당 datastore `edit`. 검사 오류는 `rpc-error`가 됩니다. |
| NETCONF `<lock>`, `<unlock>` | `lock`, `unlock`. lock의 주인은 NETCONF session입니다 (O5). partial lock은 없습니다. |
| NETCONF `<commit>`, `<discard-changes>`, `<validate>` | `commit`, `discard`, `validate` |
| NETCONF `<copy-config>` | 없음 (O1) |
| gNMI `Get`, type `CONFIG` (§3.3.1) | `running` `get` |
| gNMI `Get`, type `STATE`, `OPERATIONAL` | `operational` `get` |
| type 없는 gNMI `Get` | 두 datastore 모두. `gnmid`가 합칩니다. |
| gNMI `Set` (delete, replace, update를 한 transaction으로, §3.4.3) | 모든 항목을 담은 `running` `edit` 하나. gNMI에는 candidate가 없습니다. `union_replace`는 없습니다 (O1). |
| CLI origin의 gNMI `Set` (§2.7.1) | CLI 글자를 담아 config 실행기에 `call` |
| gNMI `Subscribe`, NETCONF notification | 필요한 datastore `subscribe` |
| CLI 명령 | 위와 같이 `edit`, `get`, `call` |

gNMI `origin`과 hub의 `datastore`는 다른 것입니다. `origin`은 schema view를 고르며 `gnmid`가 처리합니다. hub는 datastore와 YANG path만 봅니다.

### 5.4 설정과 상태의 schema는 하나

datastore를 둘로 쓰는 구성에서 상태는 `operational`에 있고 `running`과 같은 schema를 씁니다. 하나로 함께 쓰는 것이 다른 구성입니다 ([datastore-pair-design.md](datastore-pair-design.md)).

- RFC 8342 §5.3은 `<operational>`을 하나의 datastore로 정의합니다. `config true`와 `config false` node를 모두 담고, schema는 모든 설정 datastore의 schema를 포함해야 합니다.
- schema가 하나면 hub가 상태 쓰기를 YANG type으로 검사할 수 있습니다. `netconfd`와 `gnmid`가 schema가 다른 두 tree를 합치지 않아도 됩니다.
- `running`과 `operational`의 같은 path를 보면 설정이 적용됐는지 알 수 있습니다.
- `operational`의 node는 schema의 문법 규칙(계층, 이름, type)을 지켜야 합니다. 의미 규칙(`when`, `must`, `mandatory`, `unique`, `min-elements`, `max-elements`)은 어겨질 수 있습니다 (RFC 8342 §5.3). hub는 문법 규칙을 어긴 쓰기를 거절하거나 그 node를 돌려주지 않아야 합니다.

schema 없는 datastore는 YANG model이 없는 data를 위해 남습니다.

## 6. 이중화

목표는 hub 두 개, active와 standby입니다. peer는 hub 주소 목록을 알고, active가 실패하면 다른 쪽에 접속합니다. hub는 library이므로 `yhub`로 실행하거나 `netconfd`, `gnmid` 안에서 실행할 수 있습니다. 장치에서 어느 쪽을 쓸지는 미정입니다.

- `owner` datastore는 soft state입니다. provider가 다시 접속해 claim하고 다시 씁니다.
- `running`은 hard state입니다. 어떤 provider도 다시 쓸 수 없으므로 standby가 복사본을 가져야 합니다.
- hub가 실패할 때 처리 중이던 요청은 `connection_lost`로 끝납니다.

남은 항목은 O8에 있습니다.

## 7. 결정

**D2는 답 하나로 정하지 않았습니다.** 설정과 상태는 datastore 둘일 수도 하나일 수도 있습니다 ([datastore-pair-design.md](datastore-pair-design.md)).

| # | 질문 | 답 |
|---|---|---|
| D1 | 저장소를 어떻게 부르나 | `datastore` field와 순수한 YANG path. "instance" 개념 없음 (5.2) |
| D2 | 상태를 어디에 두나 | 선택 사항: datastore 하나, 또는 `running`과 `operational` (5.4) |
| D3 | client가 설정을 어떻게 바꾸나 | `netconfd`, `gnmid`, 사용자가 datastore를 씁니다. daemon과 실행기는 구독합니다 (owner, 2026-12-13). 첫 판의 command provider를 대체합니다. |
| D4 | hub는 어디서 실행하나 | `yhub`, 또는 `netconfd`/`gnmid` 안 (6절). 미정 |

## 남은 작업

아래는 모두 미완료입니다.

- O1: hub의 datastore 작업. `lock`, `unlock`, `commit`, `discard`, `validate`는 있습니다. `copy`와 `union_replace`는 없습니다.
- O2: config 실행기. 제안은 [executor-design.md](executor-design.md)에 있고 구현하지 않았습니다. HAL interface는 정의하지 않았습니다.
- O3: 적용 결과. 지금 `commit`은 daemon이나 실행기가 적용하기 전에 성공합니다. 명령이 실패할 때 client가 무엇을 받을지 owner가 정하지 않았습니다: 실패를 나중에 보이게 하고 `ok`, `running`을 되돌리고 `rpc-error`, `running`은 바뀐 채 `rpc-error`. confirmed commit(RFC 6241 §8.4)은 읽지 않았습니다.
- O4: `operational` 쓰기 경로. transaction과 의미 검사 없는 가벼운 경로가 필요합니다. 잦은 상태 쓰기의 비용은 재지 않았습니다.
- O5: lock의 주인. lock은 NETCONF session의 것인데 peer는 session이 여럿인 daemon입니다. 요청에 session id를 실어야 합니다.
- O6: 권한. 누가 어떤 path를 claim하고, 누가 `running`을 쓰고, 누가 어떤 `call`을 보낼 수 있는지 정해야 합니다. `unauthorized` 오류는 있지만 아무도 보내지 않습니다.
- O7: datastore와 path의 글자 표기 (예: `running:/interfaces`).
- O8: 이중화. active hub 선택 방법, 저장 data의 standby 복제, 재접속 후 자동 claim과 구독 (`Peer`는 아직 하지 않습니다).
- O9: 읽지 않은 표준: gNMI §3.5 (Subscribe), gNMI extensions 문서, RFC 8526, RFC 8527, 설계 문서가 적은 절을 뺀 RFC 6241, RFC 8342 §5.3.4와 §7 (origin annotation).
- O10: `netconfd`와 `gnmid`가 없습니다. 언어, protocol library, session 처리를 정하지 않았습니다.
- O11: `docs/`의 옛 파일은 아직 Simplified Technical English가 아닙니다 (AGENTS.md 규칙). 다음에 고칠 때 바꿉니다.
- O12: NETCONF 메시지 예와 오류 대응은 [protocol-mapping.md](protocol-mapping.md)에 있습니다. `netconfd`가 대응시켜야 합니다.
- O13: datastore와 설정을 나열하는 메시지 (gNMI `Capabilities`처럼). 지금은 `welcome` 메시지에 목록이 있습니다. owner가 나중에 정하기로 했습니다.
- O14: C 등 다른 언어의 peer library. C ABI와 binding은 제거했습니다 (CHANGELOG.md). `Peer` 위의 C ABI와 wire protocol의 두 번째 구현 중에서 골라야 합니다.
