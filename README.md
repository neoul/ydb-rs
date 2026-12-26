# ydb-rs — YAML DataBlock (Rust)

[libydb](https://github.com/neoul/libydb)의 개념(YAML로 만드는 계층형 data tree, path 기반 접근, hook, 프로세스 간 동기화는 hub와 peer)을 유지하면서 Rust로 새로 작성한 구현입니다. 하나의 Rust core 위에 **Rust** interface를 제공합니다. ydb stack 전체의 구조와 그 안에서 이 저장소가 맡은 부분은 [docs/introduction.ko.md](docs/introduction.ko.md)에 있습니다.

```
ydb-rs/
├── ydb/                  Rust core crate (lib + `ydb`, `yhub`, `ypeer` CLI)
│   ├── src/schema/       YANG parser, compiler, 검증 (.yang 파일)
│   └── src/xpath/        XPath 1.0 interpreter (YANG when/must용)
├── checks/               저장소 자체의 검사 (문서 link 등)
├── docs/                 참고 문서 (색인: docs/README.md), standards/ (RFC 원문 사본)
├── AGENTS.md             AI agent용 프로젝트 지침 (CLAUDE.md가 이 파일을 가리킴)
└── Makefile              build / test / install
```

Rust test는 `ydb/tests/`에 있고, YANG test용 모듈은 `ydb/tests/yang/`에 있습니다(아래 "Test 실행").

## Build · Test · Install

```sh
make            # cargo build --release → target/release/{ydb,yhub,ypeer,yyang}
make test       # 전체 test (cargo test --workspace 와 make test-bindings)
sudo make install PREFIX=/usr/local   # ydb, yhub, ypeer, yyang 설치
make install PREFIX=$HOME/.local      # sudo 없이 ~/.local/bin에 설치
```

요구 사항: Rust 1.82+. `ydbx` test에는 C compiler(`cc`)가, `make test-bindings`에는 Python 3, C++17 compiler, Go(1.27에서 확인), Node 24+(npm)가 필요합니다. Node test는 처음 실행할 때 `npm ci`로 package를 받습니다. 없는 도구의 test는 건너뛰고 그렇게 출력합니다.

### Test 실행

`make test`는 `cargo test --workspace`(Rust, C)와 `make test-bindings`(Python, C++, Go, Node)를 실행합니다. `ydbx`나 `Peer`를 고치면 `make test-bindings`도 실행해야 합니다.

자주 쓰는 Rust test 실행:

```sh
cargo test -p ydb                          # core crate 전체
cargo test -p ydb --test schema_errors     # YANG 오류·경고 test 한 파일
cargo test -p ydb --test schema_errors syntax_   # 이름에 syntax_가 들어간 test만
cargo test -p ydb -- --nocapture           # 출력 보기
cargo clippy --workspace --all-targets     # lint
cargo fmt --all --check                    # 형식 검사
```

| Rust test 파일 | 다루는 것 |
|---|---|
| `ydb/tests/schema_errors.rs` | YANG 모듈의 오류 하나하나: 문법 오류 9종과 줄 번호, 모듈 못 찾음, 로드 실패 시 상태 복원, 경고 종류별(strict에서 실패 / lenient에서 경고) |
| `ydb/tests/schema.rs` | 실제 IETF 모듈(ietf-interfaces, ietf-ip, iana-if-type)에 대한 data 검증 |
| `ydb/tests/yang.rs` | `!ydb!` tag 기반 list, leaf-list, 타입 |

YANG test용 모듈은 `ydb/tests/yang/`에 있고, 오류 test는 모듈을 임시 directory에 직접 써서 만듭니다. 모듈 수백 개를 한꺼번에 컴파일해 보는 점검은 `yyang check DIR`입니다([docs/guides/commands.md](docs/guides/commands.md)).

## Path 문법

모든 API에서 두 가지 문법을 같이 쓸 수 있습니다. 결과로 보고되는 path(hook, query, walk)는 yq 형식입니다.

| 문법 | 예 | 의미 |
|---|---|---|
| slash (libydb) | `/system/fan/0/speed` | key 나열. sequence 아래에서는 숫자가 index |
| | `/list/+` | sequence 끝에 추가 (write) |
| | `/a\/b` | `/`, `=`, `\` escape |
| yq | `.system.fan[0].speed` | key / index |
| | `."key with.dot"`, `.["k"]` | 특수문자 key |
| | `.list[-1]` | 뒤에서부터 index |
| | `.list[]`, `.list[*]`, `.map.*` | 모든 child (wildcard) |
| | `..name`, `..` | recursive descent |
| | `.list[+]`, `.list[+].name` | 새 entry 추가 후 그 안에 write |
| | `.ifs[] \| select(.name == "eth0") \| .mtu` | filter (`==`, `!=`) |
| key predicate | `/interfaces/interface[name=eth0]/mtu` | YANG list entry (gNMI/XPath 형식) |
| | `.interfaces.interface[name=eth0].mtu` | yq 형식에서도 동일 |
| | `[prefix=10.0.0.0/8][next-hop=192.0.2.1]`, `[a=1,b=2]` | 다중 key (순서 무관, `key` 문 순서로 정규화) |
| | `[name="eth 0/1"]`, `[name='x']` | 공백·특수문자가 있는 값 |
| | `[name=*]` | 모든 entry (wildcard) |
| | `.dns[.=8.8.8.8]` | leaf-list 값 |
| assignment | `/a/b=1`, `.a.b = "1"`, `.fan[+] = {speed: 50}` | `write_path`. yq 형식에서 따옴표 없는 `{…}`/`[…]`는 YAML로 해석 |

wildcard·filter가 있는 path로 `set`/`remove`하면 일치하는 모든 node에 적용되고, 처리한 개수를 돌려줍니다. wildcard 뒤의 나머지 path는 각 match 아래에 생성됩니다(`.ifs[].mtu = 1500`). 존재하지 않는 concrete path에 write하면 부모를 만듭니다(다음 step이 index면 sequence, key predicate면 YANG list, 아니면 map).

## YANG data node 대응

YANG node type은 `!ydb!` tag로 YAML node에 붙습니다. `!!`는 YAML core schema(`tag:yaml.org,2002:`) 전용 namespace라서 ydb의 handle `!ydb!`를 씁니다. 삭제 표시 `!ydb!delete`도 같은 handle입니다. `%TAG` 선언 없이도 동작하고, 출력에는 `%TAG !ydb! …` 지시자가 붙어 다른 YAML 도구도 읽을 수 있습니다. Tag가 data와 함께 다니므로 YAML 입출력에서는 별도 schema 파일 없이 YANG 구조가 유지됩니다. IPC payload에는 tag를 쓸 수 없습니다.

| YANG | YAML tag | 저장·동작 |
|---|---|---|
| container | 없음 또는 `!ydb!container` | mapping |
| presence container | `!ydb!presence` | mapping |
| list `key "name"` | `!ydb!list:name` | key 값으로 색인된 entry. 같은 key로 쓰면 merge. key의 byte 순서로 정렬(`eth10` < `eth2`, RFC 7950 §7.7.7.1) |
| list `key "a b"` | `!ydb!list:a;b` | 다중 key |
| list `ordered-by user` | `!ydb!user-list:name` | 삽입 순서 유지 |
| leaf-list | `!ydb!leaf-list`, `!ydb!user-leaf-list` | 중복 값 없음, 값으로 삭제 |
| `config false` leaf-list (YANG 1.1) | `!ydb!multi-leaf-list` | 같은 값이 여러 번 있을 수 있음, 쓴 순서 유지 |
| anydata / anyxml | `!ydb!anydata` | 임의 subtree |
| leaf 타입 | `!ydb!uint16`, `!ydb!boolean`, `!ydb!decimal64`, `!ydb!empty`, … | write 시 검증, 이후 tag 없는 write에도 타입 유지 |
| choice / case | (tag 없음) | schema 전용 개념이라 data tree에는 나타나지 않음 |

```yaml
interfaces:
  interface: !ydb!list:name
    - name: eth0
      mtu: !ydb!uint16 1500
      enabled: !ydb!boolean true
  dns: !ydb!leaf-list [1.1.1.1, 8.8.8.8]
routing:
  route: !ydb!list:prefix;next-hop
    - {prefix: 10.0.0.0/8, next-hop: 192.0.2.1, metric: 10}
```

- **list 입력 형식**: RFC 7951처럼 entry의 sequence로 쓰거나, libydb처럼 `interface: {eth0: {mtu: 1500}}` mapping으로 써도 됩니다(key leaf 자동 추가). 이후 tag 없이 쓴 data도 기존 node의 schema를 따라 merge됩니다.
- **schema 선언 API**: `define_list(".interfaces.interface", ["name"])`, `define_leaf_list(".dns")`, `set_typed(".mtu", "1500", LeafType::Uint16)`.
- **key 보호**: 기존 entry의 key leaf를 바꾸거나 지우면 `Validation` 오류를 반환합니다. key가 일부 빠진 path로 새 entry를 만들려 해도 오류입니다.
- **entry 생성**: `set("/interfaces/interface[name=eth1]/mtu", "9000")`은 key leaf `name: eth1`을 포함한 entry를 만듭니다. `.interface[+] = {name: eth2}`는 entry 안의 key leaf로 위치가 정해집니다.
- **삭제**: YAML `delete`에서 key만 있는 entry는 entry 전체를, 다른 field가 있으면 그 field만 지웁니다. leaf-list는 값으로 지웁니다.
- **출력**: YAML은 list를 entry sequence(key leaf 먼저)로 씁니다. `to_json`은 RFC 7951 형식으로 list를 배열로, `uint16`을 숫자로, `boolean`을 bool로, `empty`를 `[null]`로, 64-bit 정수와 `decimal64`를 문자열로 출력합니다.
- **변경 path**: hook과 query는 `.interfaces.interface[name=eth0].mtu` 형식, `to_slash()`는 `/interfaces/interface[name=eth0]/mtu` 형식입니다.

Tag는 node instance마다 붙습니다. 그래서 schema 없이 tag만 쓰면 list에 새 entry를 추가해도 다른 entry의 leaf 타입을 물려받지 않습니다. YANG 모듈을 로드하면 이 문제가 없어집니다(다음 절).

## YANG 모듈(.yang) 로드

`.yang` 파일을 직접 읽어 schema로 컴파일하고, 이후 모든 write를 그 schema로 검사합니다. 외부 도구(libyang, pyang) 없이 Rust로 구현했습니다.

```rust
let mut db = Ydb::new("dev");
db.add_yang_path("/usr/share/yang");                 // import 대상 검색 경로
db.load_yang("ietf-ip@2018-02-22.yang")?;            // ietf-interfaces 등 import는 자동 로드
db.load_yang_module("iana-if-type")?;                // 이름으로 로드 (최신 revision)

db.set("/interfaces/interface[name=eth0]/type", "iana-if-type:ethernetCsmacd")?;
db.set(".interfaces.interface[name=eth0].ipv4.mtu", "1500")?;     // ietf-ip augment
db.get(".interfaces.interface[name=eth0].enabled");               // Some("true"): default
db.set(".interfaces.interface[name=eth0].ipv4.mtu", "60");        // Err: outside range 68..max
for issue in db.validate() { println!("{issue}"); }               // mandatory, unique, ...
print!("{}", db.schema().unwrap().tree());                        // pyang 형식 tree
```

```sh
ydb -y ietf-ip.yang -y iana-if-type.yang -t                     # tree 출력
ydb -y ietf-ip.yang -Y /usr/share/yang -f config.yaml -V        # 로드 후 전체 검증
```

**지원 범위**

| 구분 | 내용 |
|---|---|
| 모듈 | `import`(revision-date 포함), `include`/submodule, 검색 경로, 최신 revision 자동 선택 |
| 구조 | container(presence), list(key, ordered-by, unique, min/max-elements), leaf-list, leaf, choice/case(shorthand 포함), anydata/anyxml, rpc/action/notification(input/output) |
| 재사용 | `typedef` chain(제약 누적), `grouping`/`uses`(중첩·lexical scope), `refine`, `uses` 안의 `augment`, module `augment`(다른 augment가 만든 node 대상 포함), `deviate not-supported`/`add`/`replace`/`delete`(`config`, `default`, `mandatory`, `min-elements`, `max-elements`, `must`, `type`, `unique`; RFC 7950 §7.20.3.2) |
| 타입 | 정수 8종(range), decimal64(fraction-digits, range), string(length, pattern, invert-match), enumeration, bits, boolean, empty, binary(length), union, identityref(base 파생, 다중 base), leafref(대상 타입 검사), instance-identifier |
| 쓰기 시 검사 | 정의되지 않은 node(strict), node 종류, leaf 값, path에 쓴 list key 값 |
| `validate()` | mandatory, min/max-elements, unique, choice 중복 case·mandatory choice, leafref 대상 존재(require-instance) |
| 기타 | default 값 읽기(부모가 있거나 non-presence container로 암묵 존재할 때), `config false` 구분(state data는 mandatory 검사 제외), `module:name` 형식 이름(RFC 7951)과 일반 이름 상호 매칭 |

- **자동 구조화**: schema가 list라고 하면 tag 없이 써도 key로 색인되고, `[name=eth0]` path가 바로 동작합니다. 없는 list는 path 쓰기 시 schema 모양대로 만들어집니다.
- **all-or-nothing write**: `write()`는 모든 문서를 검사한 뒤 적용하므로 일부가 틀리면 아무것도 바뀌지 않습니다.
- **strict / lenient**: 기본은 strict로, 모듈에 없는 data를 거부합니다. `set_strict(false)`로 바꾸면 모르는 data는 그대로 저장하고 아는 data만 검사합니다.
- **모듈 오류와 경고**: 모듈을 읽거나 컴파일하다 만나는 문제는 세 부류입니다.

  | 종류 (`WarningClass`) | 예 | 기본 동작 |
  |---|---|---|
  | `Unresolved` | 없는 grouping/type, 대상 없는 `augment`/`refine`/`deviation`, 재귀 grouping, 해석할 수 없는 range/length | **로드 실패** (`Error::Schema`). schema가 모듈과 조용히 달라지기 때문입니다. type은 `string`으로 바뀌어 range·pattern 검사가 사라지고, 노드는 빠집니다. |
  | `Conformance` | `current` 정의가 같은 module의 `deprecated`/`obsolete` 정의를, 또는 `deprecated` 정의가 `obsolete` 정의를 참조함(`StatusReference`, RFC 7950 §7.21.2). `deviate`가 RFC 7950 §7.20.3.2의 규칙을 어김(`InvalidDeviate`: 있는 속성의 `add`, 없는 속성의 `replace`, 값이 다른 `delete`, 대상에 맞지 않는 속성). 모듈이 자기 YANG 버전의 규칙을 어김: `yang-version`이 `1`도 `1.1`도 아님, 1.0 모듈의 1.1 전용 구문(`action`, `anydata`, 데이터 노드 안의 `notification`, `pattern`의 `modifier`, `enum`/`bit`/`identity`/`refine`의 `if-feature`와 `if-feature` 식, 다중 `base`, `input`/`output`/`notification`의 `must`, leafref의 `require-instance`, `choice` 안의 `choice`, leaf-list `default`, `import`/`include`의 `description`/`reference`), 1.0의 `xml` 접두 이름, 1.1 list key의 `when`/`if-feature`, 버전이 다른 submodule include, 1.0 모듈의 1.1 모듈 revision import, 파생 type의 `enum`/`bit`가 base의 부분집합이 아님, 1.0 모듈의 union 안 `empty`/`leafref`와 `empty` key, 1.0 모듈에서 파생 type의 `enum`/`bit` 제한, structure 이름이 같은 module의 top-level node나 다른 structure와 같음과 `rc:yang-data`가 container 하나를 만들지 않음(`InvalidStructure`, RFC 8791 §2, RFC 8040 §8) ; YANG 1.1 모듈의 잘못된 escape(`\q` 등), 따옴표 없는 문자열 안의 따옴표, 제어 문자·noncharacter (RFC 7950 §1.1, §6, §6.1.3, §9.6, §9.7, §12) | **로드 실패** (`Unresolved`와 동일). lenient에서는 경고만 남기고 YANG 1.0으로 읽습니다. |
  | `NotEnforced` | Rust regex로 바꿀 수 없는 `pattern`, `sx:structure` 자체의 `must`(`StructureMustNotEnforced`) | 로드됨, 경고. 그 pattern은 검사하지 않습니다. |
  | `Unsupported` | `deviate` 안의 extension, 로드된 것과 다른 revision의 `import`/`include` | 로드됨, 경고. |

  `set_lenient_schema(true)`(CLI `--lenient-schema`)로 바꾸면 `Unresolved`와 `Conformance`도 경고로만 남기고 로드합니다. 풀리지 않은 부분은 schema에서 빠집니다. 로드가 실패하면 이전에 로드한 모듈은 그대로입니다. 경고는 `SchemaSet::warnings()`에서 `kind`, 모듈, 줄 번호, 메시지로 읽습니다.
- **IPC**: schema가 있는 hub datastore는 맞지 않는 변경을 거절합니다([docs/schema-datastore-design.md](docs/schema-datastore-design.md)).
- **검증 범위**: IETF RFC 모듈 500개(YangModels/yang)가 경고 없이 컴파일됩니다(`yyang check DIR`).

**아직 하지 않는 것**: choice `default` case의 기본값, schema 로드 전에 이미 있던 data의 자동 변환. XSD pattern은 Rust regex로 변환하는데, 변환할 수 없는 pattern은 경고만 남기고 검사하지 않습니다(IETF 500개 모듈에서는 해당 없음).

### Feature (`if-feature`)

모든 feature는 기본으로 켜져 있습니다. `Ydb::set_features("모듈", &["f", "g"])`(또는 `SchemaSet::set_features`)를 부르면 그 모듈은 지정한 feature만 켜지고, `enable_all_features`로 되돌립니다. `if-feature` 식(`not`, `and`, `or`, 괄호; `not` > `and` > `or`)이 거짓인 노드, `uses`, `case`, `augment`, `identity`, `enum`, `bit`는 schema에서 빠지고(`refine`이 덧붙인 `if-feature`도 대상 노드의 조건에 더해집니다, RFC 7950 §7.13.2), 빠진 노드의 data는 strict에서 "not defined" 오류입니다. feature 자신의 `if-feature`가 거짓이면 그 feature도 꺼집니다. 없는 feature 이름과 해석할 수 없는 식은 `Unresolved` 경고(strict에서는 로드 실패)입니다. 현재 상태는 `SchemaSet::features()`로 읽습니다.

### 경로에 스키마 붙이기 (`attach`)

루트가 아닌 경로에 스키마를 붙입니다. 붙인 위치 아래의 쓰기, 타입 검사, `validate()`, `when`/`must`는 그 위치를 루트로 보고 붙인 스키마로 처리합니다(RFC 8528의 mount jail). 스키마 밖의 데이터는 보이지 않습니다.

```rust
let schema = std::sync::Arc::new(schema_set);              // 하나를 여러 경로에 공유
db.attach("/devices/device[name=*]/config", schema)?;      // `*`는 모든 list 항목
db.write("devices:\n  device:\n    - name: r1\n      config: {system: {hostname: edge1}}\n")?;
db.validate();   // 항목마다 붙인 스키마로 검사, 경로는 루트 기준
db.detach("/devices/device[name=*]/config")?;
```

`encode_json(at)`/`decode_json(at, json)`은 RFC 7951 JSON으로 읽고 씁니다(모듈 이름 붙인 멤버, list는 배열, 숫자·boolean·`[null]`, 64비트 정수는 문자열). 붙인 스키마의 하위 트리도 함께 처리합니다.

`encode_xml(at)`/`decode_xml(at, xml)`은 RFC 7950의 XML 매핑입니다(모듈 namespace, list는 요소 반복·키 먼저, identityref 접두사 선언). NETCONF `operation` 같은 속성은 지원하지 않습니다.

`encode_cbor(at)`/`decode_cbor(at, bytes)`는 RFC 9254 CBOR(이름 키)입니다. SID 키는 지원하지 않습니다(.sid 파일 필요).

마지막 구간은 노드여야 하고(list 항목 불가), 붙인 경로끼리는 겹칠 수 없으며, 루트에는 `load_yang`을 씁니다. 한계는 [docs/yang-datastore-design.md](docs/yang-datastore-design.md)의 "Remaining work"에 있습니다.

`Yangdb`(`Store::{Running, Candidate, Startup}`)는 NETCONF 방식의 저장소입니다. 저장소 전체 또는 하위 트리 단위의 트랜잭션(`transaction`, `edit`, `remove`), 세션별 `lock`/`lock_subtree`, `copy`, `commit`, `discard`(각 `_subtree` 포함), `diff`, `save`/`load`, 스냅샷 + 변경 로그 영속화(`open`, `checkpoint`)를 제공합니다. CLI에는 아직 없습니다. NETCONF/gNMI 편집 연산(`apply`, `union_replace`)은 [docs/yangdb-apply-design.md](docs/yangdb-apply-design.md)에 있습니다.

## 오류

library(`Error`)와 hub의 `reply`는 같은 필드를 씁니다. 전체 표(`code`, `error-tag`, YANG 위반, `rpc-error`)는 [docs/errors.md](docs/errors.md)에 있습니다.

| layer | 거절한 부분 |
|---|---|
| `transport` | 연결과 message 형식 |
| `protocol` | 누가, 언제, 어떤 값으로 요청할 수 있는가 (owner, lock, 시간 초과) |
| `data` | tree의 내용 (이미 있음, 없음, 잘못된 경로) |
| `schema` | YANG 규칙 |

문구는 `<layer> <error-tag> (<code>): <path>: <message>` 형식입니다.

```
schema invalid-value (invalid): /n: `x` is not a valid uint8
```

프로그램은 문구가 아니라 `code`로 분기합니다. 경로는 library에서는 `.ports.limit`, IPC에서는 `/ports/limit` 형식입니다.

```rust
match e.code() {
    "no_owner" => wait_for_owner(),
    "invalid" => show(e.error_path(), e.message()),
    _ => return Err(e),
}
```

`Yangdb::rpc_error(&e).to_xml()`은 NETCONF의 `rpc-error`(RFC 6241 §4.3)를 만듭니다.

## libydb 대응표

| libydb (C) | ydb-rs |
|---|---|
| `ydb_open` / `ydb_close` | `Ydb::new` / drop |
| `ydb_write(db, fmt, ...)` | `write(yaml)` (formatting은 `format!` 등 언어 기능 사용) |
| `ydb_read(db, fmt, &a, &b)` (scanf 방식) | `get(path)`, `read::<T>(path)` (serde) |
| `ydb_delete` | `delete(yaml)` |
| `ydb_path_write` / `ydb_path_delete` / `ydb_path_read` | `write_path` / `remove` / `get` |
| `!ydb!delete` tag | 표기는 같고 `%TAG` 선언 없이도 동작. prefix는 `tag:github.com/neoul/ydb-rs/`로 libydb와 다름 |
| `ydb_read_hook_add` (U1~U4 user data) | `on_read(path, closure)` |
| `ydb_write_hook_add` (suppressed 0/1) | `on_write` (node별) / `on_write_batch` (작업당 1회) |
| `ydb_onchange_hook_add` | `on_write_batch("/", …)` |
| `ydb_traverse` (leaf-only, val-only, leaf-first) | `walk(path, WalkOptions{…})` |
| `ydb_connect` / `ydb_serve` / `ydb_sync` / `ydb_whisper_*` | 제거. `yhub`와 `ypeer`(`Peer`)가 대신합니다 |
| `ylist`, `ytree`, `ymap`, `ytrie`, `yarray`, `ystr` pool | Rust std `BTreeMap`/`VecDeque` + `indexmap`으로 대체 |
| libyaml | `yaml-rust2` (pure Rust) |

## 원본 대비 바뀐 점

- **yq 스타일 path expression**: wildcard, recursive descent, `select` filter, 음수 index, `[+]` append. 원래의 slash path도 그대로 사용합니다.
- **YANG 대응**: `!ydb!` tag로 list(key 기반 접근·merge), leaf-list, 타입 있는 leaf를 표현하고, `[name=eth0]` key predicate로 접근합니다. `.yang` 모듈을 로드하면 schema 기반 검사와 default, 전체 검증까지 됩니다.
- **sequence index 접근**: 원본은 sequence를 FIFO로만 다뤘지만, 이제 index로 읽기·쓰기·삭제가 가능합니다. YAML `write`/`delete`의 FIFO 동작(끝에 추가, 앞에서 N개 제거)은 유지됩니다.
- **typed read/write**: printf/scanf 형식 대신 serde. 문자열로 저장된 scalar를 요청한 타입으로 변환합니다(`0x64`→100, `yes`→true 등).
- **변경 기록 일원화**: 모든 수정이 `Change` 목록(부모 먼저 생성, 자식 먼저 삭제)을 만들고, 이 목록 하나로 hook 통지를 처리합니다.
- **IPC protocol**: 길이(u32)와 flags(u16) header가 붙은 wire YAML message(`request` / `reply` / `notify`). 원본 C 버전과 wire 호환은 없습니다([docs/ipc-design.md](docs/ipc-design.md)).
- **제거**: 전역 registry(`ydb_get("/name/path")`), FIFO transport(`fifo://`), `!imap`, 가변 인자 API.

## IPC hub와 peer

설계는 [docs/ipc-design.md](docs/ipc-design.md)입니다. 모든 peer가 hub 하나에 접속하는 구조입니다. hub가 합쳐진 상태를 들고 있고, peer는 `register`로 path에서 맡을 역할을 알립니다. owner는 path의 **owner**로 등록해서 쓰고, subscriber는 **subscriber**로 등록해 변경을 받거나 owner를 **호출**(`call`)합니다([docs/register-design.md](docs/register-design.md)). 메시지는 `request`, `reply`, `notify` 셋이고, 하는 일은 `op`가 정합니다(docs/ipc-design.md의 "Structure").

```sh
yhub --daemon --listen unix:///run/ydb.sock --pid-file /run/ydb.pid --log-file /var/log/yhub.log
export YDB_HUB=unix:///run/ydb.sock                 # 또는 ypeer --addr ...
ypeer merge /system/fan 'speed: 10'                 # owner로 등록한 뒤 쓰기 (접속이 끊겨도 data를 남김)
ypeer get /system/fan
ypeer watch '/system/**'                         # 현재 내용, synced, 이후 변경
ypeer own /svc --reply 'state: reset' &          # /svc의 owner로 등록하고 호출에 답함 (path는 여러 개 가능)
ypeer call /svc/reset 'kind: hard'               # 소유자에게 동작 요청
ypeer own /stats --get 'cat /tmp/stats.yaml' --refresh 1000 &   # get 때 command를 실행해 최신 값을 줌 (docs/pull-read-design.md)
yhub --schema dev=a.yang,b.yang --yang-path DIR -D running:schema=dev   # schema 검사
ypeer storage -D running /var/ydb/running.yaml &   # configuration을 file에 저장하고, hub나 owner가 다시 시작하면 되돌림 (docs/storage-peer-design.md)
# 설정/상태를 datastore 둘로 (하나로 쓰려면 datastore 하나만 만듭니다. docs/datastore-pair-design.md)
yhub --schema sys=sys.yang -D running:schema=sys,content=config -D operational:schema=sys,config_from=running
# candidate에 모아 쓰고 한 번에 반영 (docs/candidate-design.md): 위 두 -D에 더해
#   -D candidate:schema=sys,content=config,commit_to=running
ypeer -D candidate commit                                                   # discard, validate
ypeer -D running own /system --apply 'cat >> /tmp/changes.yaml' &   # /system의 변경을 datastore에 들어가기 전에 받아 command로 적용 (docs/transaction-design.md)
ypeer -D running lock                             # datastore 잠금 (멈출 때까지)
ypeer peers fan                                   # 이름으로 peer 찾기 (id, 역할, transport, pid/uid)
```

`ypeer`는 `-D`가 없으면 hub가 알려 주는 첫 datastore를 씁니다. 없는 datastore를 지정하면 hub가 가진 목록과 함께 오류를 냅니다.

Rust에서는 `ydb::HubServer`와 `ydb::Peer`를 씁니다. hub 옵션은 `yhub --help`, peer 명령은 `ypeer --help`를 보세요.

## 다른 언어에서: `libydbx`

`ydbx` crate는 `Peer`의 기능을 C ABI로 내보내는 library입니다. 원본 `libydb`와 구분하려고 `x`를 붙였습니다. 설계와 계획은 [docs/ffi-design.md](docs/ffi-design.md)입니다.

| 언어 | 위치 | 상태 |
|---|---|---|
| C | `ydbx/include/ydbx.h` | 있음 |
| Python | `ydbx/python/ydbx/` (`ctypes`) | 있음. 설치 package는 아직 없음 |
| C++17 | `ydbx/include/ydbx.hpp` (header 하나, `ydbx.h` 위의 class) | 있음 |
| Go | `ydbx/go/` (`cgo`). peer 하나를 goroutine들이 함께 쓰고, 알림은 channel로 받음 | 있음 |
| Node 24 (TypeScript) | `ydbx/node/` (`koffi`). 각 함수가 `Promise`를 돌려주고, peer마다 worker thread 하나를 씀. Linux(glibc) 전용. 지금은 저장소 안에서 쓰는 샘플이며 다른 project에 설치할 수 없음(build 단계는 향후 선택) | 있음 |

data는 YAML 문자열로 주고받습니다. 자체 event loop에서는 `ydbx_fd()`(Python은 `fileno()`)를 감시하다가 readable이면 `poll`을 부릅니다.

```sh
cargo build --release                      # target/release/libydbx.so, libydbx.a, yhub
target/release/yhub &

# C
cc -Iydbx/include -o owner ydbx/examples/owner.c -Ltarget/release -lydbx -Wl,-rpath,$PWD/target/release
cc -Iydbx/include -o subscriber ydbx/examples/subscriber.c -Ltarget/release -lydbx -Wl,-rpath,$PWD/target/release

# Python
export YDBX_LIBRARY=$PWD/target/release/libydbx.so PYTHONPATH=$PWD/ydbx/python
python3 ydbx/python/examples/owner.py & # "ready"를 출력하고 대기
./subscriber                               # C, C++, Python, Go, Node의 sample은 서로 섞어 쓸 수 있음
# C++, Go, Node sample: ydbx/{cpp,go,node}/examples/ (실행 명령은 각 파일의 첫 주석)
```

```python
import ydbx

with ydbx.Peer("unix-abstract://yhub", "app") as peer:
    peer.register("main", "/x", owner=True)
    peer.merge("main", "/x/y", "1")
    print(peer.get("main", "/x").yaml)
```

## 제한 사항

- YAML의 complex key(mapping이나 sequence를 mapping의 key로 쓰는 `? [a, b]` 형태)는 지원하지 않습니다(원본과 동일). YANG list의 `key "a b"`처럼 스칼라 leaf 여러 개로 이루어진 다중 key는 지원합니다(경로 `[a=1,b=2]`, 위 표 참고).
- scalar만 있는 YAML 문서는 root에 merge할 수 없어서 error를 반환합니다.

## 미완료 항목

- **owner의 오류 상세**: owner가 `call`을 거절할 때 `code`와 문장만 보낼 수 있습니다. `error-tag`, `error-path` 등을 싣는 API는 후작업입니다([docs/errors.md](docs/errors.md)).
- **callback**: C API는 `ydbx_serve`로, C++ header는 `Peer::serve`로 요청마다 callback을 부릅니다. Python package에는 아직 callback이 없고, blocking `ydbx_register`는 callback을 받지 않습니다([docs/callback-design.md](docs/callback-design.md)).
- **register**: 모든 owner는 `get`(자기 data를 hub에 줌)과 `apply`에 답해야 하고, `handles`에는 `call`·`check`만 적습니다. owner가 첫 `get`에 답하기 전과 `unregister` 없이 끊긴 뒤에는 그 path의 변경이 `owner_lost`로 거절됩니다. 사라진 program의 목록 entry를 지우는 administrator 요청은 아직 없습니다([docs/owner-load-design.md](docs/owner-load-design.md)). 같은 `group`의 peer 가운데 먼저 등록한 peer 하나가 active이고, `get`·`call`·`check`·`apply`와 state 쓰기는 active peer만 맡습니다. 서로 다른 group은 같은 path를 가질 수 있고(`call`은 한 path에 한 group만), 변경은 그 node를 path로 덮는 owner 모두에게 갑니다. group 안에서 선호하는 active peer를 정하는 순위는 아직 없습니다([docs/write-rule-design.md](docs/write-rule-design.md)).
- **transaction**: `edit`·`commit`은 path의 owner에게 `check`·`apply`를 그 path에서 바뀐 것의 목록(`changes`)과 함께 보내고, 실패하면 목록을 뒤집은 `apply`(`back: true`)를 다시 보냅니다. owner는 자기 path의 data를 local에 보관하고, `Peer::trees`가 변경 전후의 tree 두 개를 root부터 만들어 줍니다. member가 없는 presence container는 tree에 남고(hub가 `!ydb!presence` tag로 알려 줌), hub가 취소한 요청과 이미 답한 요청은 tree를 주지 않습니다. 여러 message로 나눠 보내기, stub tool은 아직 없습니다([docs/transaction-design.md](docs/transaction-design.md)의 "Remaining work").
- **owner의 push**: owner가 자기 path에 보낸 configuration `edit`은 hub 설정 `owner_edit`(`accept` 기본, `ask`)에 따라 처리되고, 다른 peer의 lock이 막지 않습니다. `accept`에서 전체 검사가 찾은 것은 `reply`의 `warnings`로 옵니다. 이 경고는 Rust `Peer`와 `ypeer`에만 있고 `ydbx`와 각 언어 package에는 아직 없습니다. candidate의 첫 변경 뒤에 target이 바뀌면 `commit`은 `version_mismatch`로 실패하고, client는 `discard` 뒤 다시 바꿉니다. target의 어느 node가 바뀌어도 실패합니다([docs/owner-edit-design.md](docs/owner-edit-design.md)).
- **register의 library**: library가 등록한 함수로 role을 정하는 기능도 없습니다([docs/register-design.md](docs/register-design.md)의 "Remaining work").
- **pull on read**: `refresh_ms`를 적은 owner에게 다른 peer의 `get` 때 최신 값을 요청합니다(`refresh_ms`가 최소 간격). 구독의 initial 내용은 이 요청을 일으키지 않고, hub가 다시 시작하면 guard 시간을 잊습니다([docs/pull-read-design.md](docs/pull-read-design.md)).
- **IPC hub**: 한계는 [docs/ipc-design.md](docs/ipc-design.md)의 "Remaining work"에 있습니다. 주요한 것: `copy`·`union_replace` 없음, 인증·인가 없음, hub 이중화 없음, 구독이 변경의 일부만 걸러 주지 못함(전체를 보냄), 요청 payload의 `!ydb!` tag는 `edit`의 list tag만 가능, peer library는 Rust, C(`libydbx`), C++, Python, Go, Node만 있음([docs/ffi-design.md](docs/ffi-design.md)), datastore version이 datastore마다 하나라서 상관없는 변경에도 조건부 `edit`가 거절됨(TODO). non-blocking 요청(`start`, `cancel`)은 Rust `Peer`, `libydbx`, 각 언어 package에서 지원하지만([docs/event-loop.md](docs/event-loop.md)) `connect`는 blocking이고, 여러 thread가 `Peer` 하나를 공유할 수 없음([docs/nonblocking-design.md](docs/nonblocking-design.md)). `Peer` 재접속([docs/reconnect-design.md](docs/reconnect-design.md))은 option `reconnect`를 켜야 하고, 주소 하나에만 다시 붙으며, 끊긴 동안의 write는 peer가 local data로 가진 owner registration에만 가능하고, 재접속 뒤 `get` event의 payload로 program에 돌아오며 program이 그것으로 답해야 hub에 들어감.
- **edit tree**: `SchemaSet::edits_from_tree`는 NETCONF `insert`·`key`·`value` attribute를 거절하고, leaf point 옆의 다른 annotation도 거절합니다. `Yangdb::apply`와 `ydbx`, binding에는 edit option `before`가 없습니다([docs/edit-tree-design.md](docs/edit-tree-design.md)).
- **node의 시각과 owner**: `get`의 `metadata`(언제 바뀌었는지, owner가 누구인지)는 Rust `Peer`와 `ypeer`에만 있습니다. `ydbx`와 각 언어 package에는 아직 없고, 시각은 저장하지 않으므로 hub가 다시 시작하면 data가 다시 들어온 시각이 됩니다([docs/node-metadata-design.md](docs/node-metadata-design.md)).
- **저장된 configuration**: hub는 저장하지 않고 `ypeer storage`가 저장합니다. `edit`의 `ok`는 disk에 썼다는 뜻이 아닙니다. storage peer가 없는 동안 owner가 다시 load하고 client가 같은 path를 바꾸면 file의 값이 이깁니다. message 하나(`max_frame`, 기본 16 MiB)보다 큰 configuration은 저장되지만 되돌리지 못하며, 그 크기가 되면 경고합니다. 요청할 때만 저장하는 mode와 여러 version 보관은 아직 없습니다([docs/storage-peer-design.md](docs/storage-peer-design.md)).
- **YANG library**: hub의 `get_library`·`get_module`은 Rust `Peer`에만 있습니다. `ydbx`와 각 언어 package에는 아직 없고, `max_frame`보다 큰 module text는 보낼 수 없습니다([docs/yang-library-design.md](docs/yang-library-design.md)).

[docs/yang-1.0-vs-1.1.md](docs/yang-1.0-vs-1.1.md)의 분석에서 나온, 아직 해결되지 않은 YANG 항목입니다.

- **`when`/`must` 평가의 근사**: `validate()`가 `must`와 `when`을 XPath로 평가합니다(RFC 7950 §7.5.3, §7.21.5, §8.1). 거짓 `when` 아래의 데이터는 오류이고, `mandatory`/`min-elements`/mandatory `choice`는 노드나 조상의 `when`이 거짓일 때만 면제합니다. 남은 근사는 [docs/xpath-design.md](docs/xpath-design.md)의 "Remaining work"에 있습니다(`when` 순환은 데이터에 있는 노드만 검출 등).
- **연산 검증**: `validate_input`/`validate_output`/`validate_notification`이 `rpc`, `action`, `notification`의 파라미터를 검증합니다(타입, `mandatory`, `when`, `must`). 연산 입출력과 알림의 JSON/XML/CBOR 인코딩, CLI, `Yangdb`와의 연결은 아직 없습니다. hub는 schema가 있는 datastore의 `call`/`event`를 검사합니다([docs/call-event-design.md](docs/call-event-design.md)). 자세한 한계는 [docs/xpath-design.md](docs/xpath-design.md)의 "Remaining work"에 있습니다.
- **루트 수준 mandatory**: 데이터 트리가 비어 있으면 최상위 노드의 `mandatory` 검사를 하지 않습니다(`validate()`는 루트를 "존재하지 않음"으로 취급). 컨테이너 안의 mandatory는 해당 컨테이너에 데이터가 있을 때 검사합니다.
- **문자열 규칙**: 렉서는 1.0과 1.1의 규칙을 모두 받아들이고, `yang-version 1.1` 모듈에서만 위반을 경고합니다. 1.1 모듈의 `string` leaf는 데이터에 noncharacter가 있으면 검증 오류입니다(1.0 모듈은 허용). 공백 정리를 escape 치환보다 먼저 합니다(RFC 7950 §6.1.3).
- **enum 값**: 파생 type의 `enum`에 `value`를 다시 쓸 때 base와 같은지는 검사하지 않습니다(이름만 비교).
- **XPath 노출**: `SchemaSet::xpath`는 Rust API뿐입니다. CLI는 아직 없습니다.
- **`if-feature`**: feature 선택은 Rust API(`set_features`)로만 합니다. CLI 옵션은 아직 없습니다.
- **모듈 revision**: 모듈을 이름으로만 구분합니다. 같은 모듈의 다른 revision을 import하면 먼저 로드된 것을 쓰고 경고(`RevisionNotLoaded`)를 냅니다.
- **YANG data structure**: `sx:structure`, `sx:augment-structure`(RFC 8791)와 `rc:yang-data`(RFC 8040 §8)는 datastore의 data가 아닙니다. `SchemaSet::structure_schema`로 그 data를 검사하는 schema를 얻습니다. `sx:structure` 자체의 `must`는 검사하지 않습니다([docs/yang-datastore-design.md](docs/yang-datastore-design.md)).
- **metadata annotation**: YAML의 `@` key로 쓰고 node에 저장합니다(RFC 7952). JSON은 `@` member로, XML은 attribute로 주고받습니다(`encode_json_with_metadata`, `encode_xml_with_metadata`). CBOR 변환과 hub·peer는 아직 annotation을 싣지 않습니다([docs/yang-datastore-design.md](docs/yang-datastore-design.md)).
- **schema 없는 leaf-list**: 위치로 쓰면(`/dns[1]`) 같은 값이 두 번 들어갈 수 있습니다([docs/leaf-list-design.md](docs/leaf-list-design.md)).
