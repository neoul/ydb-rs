# ydb-rs — YAML DataBlock (Rust)

[libydb](https://github.com/neoul/libydb)의 개념(YAML로 만드는 계층형 data tree, path 기반 접근, hook, 프로세스 간 publish/subscribe 동기화)을 유지하면서 Rust로 새로 작성한 구현입니다. 하나의 Rust core 위에 **Rust · C · C++ · Python · TypeScript** interface를 제공합니다.

```
ydb-rs/
├── ydb/                  Rust core crate (lib + `ydb` CLI)
│   ├── src/schema/       YANG parser, compiler, 검증 (.yang 파일)
│   └── src/xpath/        XPath 1.0 interpreter (YANG when/must용)
├── ydb-ffi/              C ABI → libydb.so / libydb.a (soname libydb.so.0)
├── include/ydb.h         C header
├── include/ydb.hpp       C++17 header-only wrapper (RAII, std::function hook, exception)
├── bindings/python/      Python package (ctypes, 외부 의존성 없음)
├── bindings/typescript/  Node.js/TypeScript module (koffi FFI)
├── examples/{c,cpp}/     C/C++ example 겸 smoke test
├── docs/                 참고 문서: YANG RFC 목록, 1.0/1.1 비교, standards/ (RFC 원문 사본)
├── AGENTS.md             AI agent용 프로젝트 지침 (CLAUDE.md가 이 파일을 가리킴)
├── Makefile              build / test / install
└── ydb.pc.in             pkg-config
```

Rust test는 `ydb/tests/`에 있고, YANG test용 모듈은 `ydb/tests/yang/`에 있습니다(아래 "Test 실행").

## Build · Test · Install

```sh
make            # cargo build --release → target/release/libydb.{so,a}, ydb CLI
make test       # Rust + C + C++ + Python + TypeScript 전체 test
sudo make install PREFIX=/usr/local   # lib, header, CLI, pkg-config 설치
```

요구 사항: Rust 1.82+, (C/C++) gcc/g++, (Python) 3.9+, (TypeScript) Node.js 22.18+.

### Test 실행

`make test`가 전부 실행합니다. 언어별로 따로 돌릴 수도 있습니다.

| 대상 | 명령 | 내용 |
|---|---|---|
| Rust | `make test-rust` (= `cargo test --workspace`) | core 단위·통합 test, doc test, FFI 오류 코드 매핑 |
| C | `make test-c` | `examples/c/example.c`를 `-Wall -Wextra -Werror`로 빌드해 실행 (assert 기반) |
| C++ | `make test-cpp` | `examples/cpp/example.cpp` |
| Python | `make test-python` | `bindings/python/test_ydb.py` (`unittest`) |
| TypeScript | `make test-ts` | `bindings/typescript/test/ydb.test.ts` (`node --test`) |

C, C++, Python, TypeScript test는 먼저 `cargo build --release`로 `target/release/libydb.so`를 만든 뒤 그 library를 씁니다(`make`가 순서를 맞춥니다). Python이나 TypeScript test 파일을 직접 실행하려면 library 경로를 알려 줘야 합니다.

```sh
(cd bindings/python && YDB_LIBRARY=$OLDPWD/target/release/libydb.so python3 -m unittest -v test_ydb)
(cd bindings/typescript && YDB_LIBRARY=$OLDPWD/target/release/libydb.so node --test test/ydb.test.ts)
```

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
| `ydb/tests/yang.rs` | `!yang!` tag 기반 list, leaf-list, 타입 |
| `ydb/tests/ipc.rs` | publish/subscribe 동기화 |

YANG test용 모듈은 `ydb/tests/yang/`에 있고, 오류 test는 모듈을 임시 directory에 직접 써서 만듭니다. 모듈 수백 개를 한꺼번에 컴파일해 보는 점검은 `cargo run --release -p ydb --example yangcheck -- DIR`입니다.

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

YANG node type은 `!yang!` tag로 YAML node에 붙습니다. `!!`는 YAML core schema(`tag:yaml.org,2002:`) 전용 namespace라서 별도 handle을 씁니다. `%TAG` 선언 없이도 동작하고, 출력에는 `%TAG !yang! …` 지시자가 붙어 다른 YAML 도구도 읽을 수 있습니다. Tag가 data와 함께 다니므로(YAML 입출력, IPC) 별도 schema 파일 없이 YANG 구조가 유지됩니다.

| YANG | YAML tag | 저장·동작 |
|---|---|---|
| container | 없음 또는 `!yang!container` | mapping |
| presence container | `!yang!presence` | mapping |
| list `key "name"` | `!yang!list:name` | key 값으로 색인된 entry. 같은 key로 쓰면 merge, key 자연 정렬(`eth2` < `eth10`) |
| list `key "a b"` | `!yang!list:a;b` | 다중 key |
| list `ordered-by user` | `!yang!user-list:name` | 삽입 순서 유지 |
| leaf-list | `!yang!leaf-list`, `!yang!user-leaf-list` | 중복 값 없음, 값으로 삭제 |
| anydata / anyxml | `!yang!anydata` | 임의 subtree |
| leaf 타입 | `!yang!uint16`, `!yang!boolean`, `!yang!decimal64`, `!yang!empty`, … | write 시 검증, 이후 tag 없는 write에도 타입 유지 |
| choice / case | (tag 없음) | schema 전용 개념이라 data tree에는 나타나지 않음 |

```yaml
interfaces:
  interface: !yang!list:name
    - name: eth0
      mtu: !yang!uint16 1500
      enabled: !yang!boolean true
  dns: !yang!leaf-list [1.1.1.1, 8.8.8.8]
routing:
  route: !yang!list:prefix;next-hop
    - {prefix: 10.0.0.0/8, next-hop: 192.0.2.1, metric: 10}
```

- **list 입력 형식**: RFC 7951처럼 entry의 sequence로 쓰거나, libydb처럼 `interface: {eth0: {mtu: 1500}}` mapping으로 써도 됩니다(key leaf 자동 추가). 이후 tag 없이 쓴 data도 기존 node의 schema를 따라 merge됩니다.
- **schema 선언 API**: `define_list(".interfaces.interface", ["name"])`, `define_leaf_list(".dns")`, `set_typed(".mtu", "1500", LeafType::Uint16)`. C/C++/Python/TypeScript에도 같은 함수가 있습니다.
- **key 보호**: 기존 entry의 key leaf를 바꾸거나 지우면 `Validation` 오류(C: `YDB_E_INVALID`)를 반환합니다. key가 일부 빠진 path로 새 entry를 만들려 해도 오류입니다.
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

C/C++/Python/TypeScript에서는 `load_yang`, `add_yang_path`, `set_strict`, `set_lenient_schema`, `validate`(JSON), `schema_tree`를 씁니다.

**지원 범위**

| 구분 | 내용 |
|---|---|
| 모듈 | `import`(revision-date 포함), `include`/submodule, 검색 경로, 최신 revision 자동 선택 |
| 구조 | container(presence), list(key, ordered-by, unique, min/max-elements), leaf-list, leaf, choice/case(shorthand 포함), anydata/anyxml, rpc/action/notification(input/output) |
| 재사용 | `typedef` chain(제약 누적), `grouping`/`uses`(중첩·lexical scope), `refine`, `uses` 안의 `augment`, module `augment`(다른 augment가 만든 node 대상 포함), `deviate not-supported` |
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
  | `Unresolved` | 없는 grouping/type, 대상 없는 `augment`/`refine`/`deviation`, 재귀 grouping, 해석할 수 없는 range/length | **로드 실패** (`Error::Schema`, C `YDB_E_SCHEMA`). schema가 모듈과 조용히 달라지기 때문입니다. type은 `string`으로 바뀌어 range·pattern 검사가 사라지고, 노드는 빠집니다. |
  | `Conformance` | 모듈이 자기 YANG 버전의 규칙을 어김: `yang-version`이 `1`도 `1.1`도 아님, 1.0 모듈의 1.1 전용 구문(`action`, `anydata`, 데이터 노드 안의 `notification`, `pattern`의 `modifier`, `enum`/`bit`/`identity`/`refine`의 `if-feature`와 `if-feature` 식, 다중 `base`, `input`/`output`/`notification`의 `must`, leafref의 `require-instance`, `choice` 안의 `choice`, leaf-list `default`, `import`/`include`의 `description`/`reference`), 1.0의 `xml` 접두 이름, 1.1 list key의 `when`/`if-feature`, 버전이 다른 submodule include, 1.0 모듈의 1.1 모듈 revision import, 파생 type의 `enum`/`bit`가 base의 부분집합이 아님, 1.0 모듈의 union 안 `empty`/`leafref`와 `empty` key, 1.0 모듈에서 파생 type의 `enum`/`bit` 제한 ; YANG 1.1 모듈의 잘못된 escape(`\q` 등), 따옴표 없는 문자열 안의 따옴표, 제어 문자·noncharacter (RFC 7950 §1.1, §6, §6.1.3, §9.6, §9.7, §12) | **로드 실패** (`Unresolved`와 동일). lenient에서는 경고만 남기고 YANG 1.0으로 읽습니다. |
  | `NotEnforced` | Rust regex로 바꿀 수 없는 `pattern` | 로드됨, 경고. 그 pattern은 검사하지 않습니다. |
  | `Unsupported` | `deviate add/replace/delete` | 로드됨, 경고. |

  `set_lenient_schema(true)`(CLI `--lenient-schema`)로 바꾸면 `Unresolved`와 `Conformance`도 경고로만 남기고 로드합니다. 풀리지 않은 부분은 schema에서 빠집니다. 로드가 실패하면 이전에 로드한 모듈은 그대로입니다. 경고는 `SchemaSet::warnings()`에서 `kind`, 모듈, 줄 번호, 메시지로 읽습니다.
- **IPC**: 원격에서 받은 변경도 같은 schema로 검사하고, 맞지 않는 변경은 경고를 남기고 건너뜁니다.
- **검증 범위**: IETF RFC 모듈 500개(YangModels/yang)가 경고 없이 컴파일됩니다(`cargo run --example yangcheck -- DIR`).

**아직 하지 않는 것**: `deviate add/replace/delete`, choice `default` case의 기본값, schema 로드 전에 이미 있던 data의 자동 변환. XSD pattern은 Rust regex로 변환하는데, 변환할 수 없는 pattern은 경고만 남기고 검사하지 않습니다(IETF 500개 모듈에서는 해당 없음).

### Feature (`if-feature`)

모든 feature는 기본으로 켜져 있습니다. `Ydb::set_features("모듈", &["f", "g"])`(또는 `SchemaSet::set_features`)를 부르면 그 모듈은 지정한 feature만 켜지고, `enable_all_features`로 되돌립니다. `if-feature` 식(`not`, `and`, `or`, 괄호; `not` > `and` > `or`)이 거짓인 노드, `uses`, `case`, `augment`, `identity`, `enum`, `bit`는 schema에서 빠지고, 빠진 노드의 data는 strict에서 "not defined" 오류입니다. feature 자신의 `if-feature`가 거짓이면 그 feature도 꺼집니다. 없는 feature 이름과 해석할 수 없는 식은 `Unresolved` 경고(strict에서는 로드 실패)입니다. 현재 상태는 `SchemaSet::features()`로 읽습니다.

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

`Datastores`(`Store::{Running, Candidate, Startup}`)는 NETCONF 방식의 저장소입니다. 저장소 전체 또는 하위 트리 단위의 트랜잭션(`transaction`, `edit`, `remove`), 세션별 `lock`/`lock_subtree`, `copy`, `commit`, `discard`(각 `_subtree` 포함), `diff`, `save`/`load`, 스냅샷 + 변경 로그 영속화(`open`, `checkpoint`)를 제공합니다. CLI와 바인딩에는 아직 없습니다.

마지막 구간은 노드여야 하고(list 항목 불가), 붙인 경로끼리는 겹칠 수 없으며, 루트에는 `load_yang`을 씁니다. 한계는 [docs/yang-datastore-design.md](docs/yang-datastore-design.md)의 "Remaining work"에 있습니다.

## 오류 코드

Rust `Error` variant와 C 오류 코드(`ydb_res`)의 대응입니다. C++은 `ydb::Error::code()`, Python은 `YdbError.code`, TypeScript는 `YdbError.code`로 같은 값을 받습니다.

| Rust `Error` | C | 의미 |
|---|---|---|
| `Yaml` | `YDB_E_YAML` (2) | YAML 입력이 잘못되었거나 지원하지 않는 구문 |
| `InvalidPath` | `YDB_E_PATH` (3) | path 문법 오류, 또는 이 연산에 쓸 수 없는 path (wildcard 등) |
| `PathMismatch` | `YDB_E_PATH_MISMATCH` (16) | 문법은 맞지만 data와 안 맞는 path: sequence에 index 아닌 key, 범위 밖 index, list key 불일치 |
| `NotFound` | `YDB_E_NOT_FOUND` (4) | 해당 node 없음 |
| `Validation` | `YDB_E_INVALID` (13) | data가 YANG type, key, schema 위반 |
| `Schema { file, line, msg }` | `YDB_E_SCHEMA` (14) | `.yang` 모듈 문법 오류, `module` 구문 없음, (strict일 때) 풀리지 않는 참조 |
| `ModuleNotFound { name, search }` | `YDB_E_MODULE_NOT_FOUND` (15) | import/include/이름으로 지정한 모듈이 search path에 없음 |
| `Deserialize` / `Serialize` | `YDB_E_TYPE` (5) | Rust 타입 변환 실패 |
| `InvalidAddress` / `InvalidFlags` | `YDB_E_INVALID_ARGS` (1) | 잘못된 주소·flag·인자 |
| `NotConnected` / `AlreadyConnected` | `YDB_E_NO_CONN` (8) / `YDB_E_CONN` (9) | IPC 연결 상태 |
| `Timeout` / `Protocol` / `Io` | `YDB_E_TIMEOUT` (7) / `YDB_E_PROTOCOL` (10) / `YDB_E_IO` (6) | IPC·OS 오류 |

`YDB_E_BUSY` (11)는 callback 안에서의 재진입, `YDB_E_PANIC` (12)는 내부 오류입니다.

## libydb 대응표

| libydb (C) | ydb-rs |
|---|---|
| `ydb_open` / `ydb_close` | `Ydb::new` / drop · `ydb_open` / `ydb_close` |
| `ydb_write(db, fmt, ...)` | `write(yaml)` (formatting은 `format!` 등 언어 기능 사용) |
| `ydb_read(db, fmt, &a, &b)` (scanf 방식) | `get(path)`, `read::<T>(path)` (serde), Python `to_python`, TS `toObject` |
| `ydb_delete` | `delete(yaml)` |
| `ydb_path_write` / `ydb_path_delete` / `ydb_path_read` | `write_path` / `remove` / `get` |
| `!ydb!delete` tag | 동일 (`%TAG` 선언 없이도 동작) |
| `ydb_read_hook_add` (U1~U4 user data) | `on_read(path, closure)` |
| `ydb_write_hook_add` (suppressed 0/1) | `on_write` (node별) / `on_write_batch` (작업당 1회) |
| `ydb_onchange_hook_add` | `on_write_batch("/", …)` |
| `ydb_traverse` (leaf-only, val-only, leaf-first) | `walk(path, WalkOptions{…})` |
| `ydb_connect` / `ydb_serve` / `ydb_fd` | `connect` / `serve` / `fd` |
| `ydb_sync`, `ydb_whisper_merge/delete` | `sync`, `whisper_write/delete` |
| `ylist`, `ytree`, `ymap`, `ytrie`, `yarray`, `ystr` pool | Rust std `BTreeMap`/`VecDeque` + `indexmap`으로 대체 |
| libyaml | `yaml-rust2` (pure Rust) |

## 원본 대비 바뀐 점

- **yq 스타일 path expression**: wildcard, recursive descent, `select` filter, 음수 index, `[+]` append. 원래의 slash path도 그대로 사용합니다.
- **YANG 대응**: `!yang!` tag로 list(key 기반 접근·merge), leaf-list, 타입 있는 leaf를 표현하고, `[name=eth0]` key predicate로 접근합니다. `.yang` 모듈을 로드하면 schema 기반 검사와 default, 전체 검증까지 됩니다.
- **sequence index 접근**: 원본은 sequence를 FIFO로만 다뤘지만, 이제 index로 읽기·쓰기·삭제가 가능합니다. YAML `write`/`delete`의 FIFO 동작(끝에 추가, 앞에서 N개 제거)은 유지됩니다.
- **typed read/write**: printf/scanf 형식 대신 serde. 문자열로 저장된 scalar를 요청한 타입으로 변환합니다(`0x64`→100, `yes`→true 등).
- **변경 기록 일원화**: 모든 수정이 `Change` 목록(부모 먼저 생성, 자식 먼저 삭제)을 만들고, 이 목록 하나로 hook 통지와 IPC 전송을 처리합니다.
- **IPC protocol**: 길이(u32)와 flags(u16) header가 붙은 JSON message(Hello / Patch / SyncRequest / SyncResponse / Whisper). 원본 C 버전과 wire 호환은 없습니다.
- **안전성**: FFI 경계에서 panic을 잡고(`YDB_E_PANIC`), 재진입 호출은 `YDB_E_BUSY`로 막습니다. valgrind 기준 leak 0입니다.
- **제거**: 전역 registry(`ydb_get("/name/path")`), FIFO transport(`fifo://`), `!imap`, 가변 인자 API.

## IPC hub와 peer (새 구조)

설계는 [docs/ipc-design.md](docs/ipc-design.md)입니다. 기존 `connect`/`serve`와는 별개로, 모든 peer가 hub 하나에 접속하는 구조입니다. hub가 합쳐진 상태를 들고 있고, provider가 path를 **claim**(소유)해서 쓰고, consumer가 **구독**하거나 소유자에게 **요청**합니다.

```sh
ydb-hub --daemon --listen unix:///run/ydb.sock --pid-file /run/ydb.pid --log-file /var/log/ydb-hub.log
export YDB_HUB=unix:///run/ydb.sock                 # 또는 ydb peer --addr ...
ydb peer put /system/fan 'speed: 10'                # claim 후 쓰기 (put은 접속이 끊겨도 data를 남김)
ydb peer get /system/fan
ydb peer watch '/system/**'                         # 현재 내용, synced, 이후 변경
ydb peer serve /svc 'state: reset' &                # /svc를 claim하고 요청에 답함
ydb peer request /svc/reset 'kind: hard'            # 소유자에게 요청
ydb peer find fan                                   # 이름으로 peer 찾기 (id, 역할, transport, pid/uid)
```

Rust에서는 `ydb::HubServer`와 `ydb::Peer`를 씁니다. hub 옵션은 `ydb-hub --help`, peer 명령은 `ydb peer --help`를 보세요.

## 제한 사항

- YAML의 complex key(mapping이나 sequence를 mapping의 key로 쓰는 `? [a, b]` 형태)는 지원하지 않습니다(원본과 동일). YANG list의 `key "a b"`처럼 스칼라 leaf 여러 개로 이루어진 다중 key는 지원합니다(경로 `[a=1,b=2]`, 위 표 참고).
- scalar만 있는 YAML 문서는 root에 merge할 수 없어서 error를 반환합니다.
- subscriber는 자동으로 재연결하지 않습니다. 연결이 끊긴 publisher의 data도 지우지 않고 그대로 남습니다.
- `sync`는 직접 연결된 publisher의 read hook만 실행합니다(다른 subscriber의 read hook으로는 전달하지 않음).
- `serve()`는 호출한 thread를 block합니다. TypeScript에서는 `serveInBackground()`나 짧은 timeout을 사용하세요.

## 미완료 항목

- **IPC hub**: 첫 구현의 한계는 [docs/ipc-design.md](docs/ipc-design.md)의 "Remaining work"에 있습니다. 주요한 것: `yangdb` instance 없음(스키마 검사·lock·commit), 인증·인가 없음, hub 이중화 없음, `Peer` 재접속 없음, 구독이 변경의 일부만 걸러 주지 못함(전체를 보냄), payload에 `!yang!` tag 불가, C/C++/Python/TypeScript 바인딩 없음, `Ydb::connect/serve/sync`는 아직 옛 프로토콜.

[docs/yang-1.0-vs-1.1.md](docs/yang-1.0-vs-1.1.md)의 분석에서 나온, 아직 해결되지 않은 YANG 항목입니다.

- **`when`/`must` 평가의 근사**: `validate()`가 `must`와 `when`을 XPath로 평가합니다(RFC 7950 §7.5.3, §7.21.5, §8.1). 거짓 `when` 아래의 데이터는 오류이고, `mandatory`/`min-elements`/mandatory `choice`는 노드나 조상의 `when`이 거짓일 때만 면제합니다. 남은 근사는 [docs/xpath-design.md](docs/xpath-design.md)의 "Remaining work"에 있습니다(`when` 순환은 데이터에 있는 노드만 검출 등).
- **연산 검증**: `validate_input`/`validate_output`/`validate_notification`이 `rpc`, `action`, `notification`의 파라미터를 검증합니다(타입, `mandatory`, `when`, `must`). 연산 입출력과 알림의 JSON/XML/CBOR 인코딩, CLI와 C/C++/Python/TypeScript 바인딩, `Datastores`와의 연결은 아직 없습니다. 자세한 한계는 [docs/xpath-design.md](docs/xpath-design.md)의 "Remaining work"에 있습니다.
- **`must`의 `error-app-tag`**: `error-message`만 보관하고 `error-app-tag`(RFC 7950 §7.5.4.2)는 읽지도 저장하지도 않아서 `validate()`의 오류에 실리지 않습니다.
- **루트 수준 mandatory**: 데이터 트리가 비어 있으면 최상위 노드의 `mandatory` 검사를 하지 않습니다(`validate()`는 루트를 "존재하지 않음"으로 취급). 컨테이너 안의 mandatory는 해당 컨테이너에 데이터가 있을 때 검사합니다.
- **문자열 규칙**: 렉서는 1.0과 1.1의 규칙을 모두 받아들이고, `yang-version 1.1` 모듈에서만 위반을 경고합니다. 1.1 모듈의 `string` leaf는 데이터에 noncharacter가 있으면 검증 오류입니다(1.0 모듈은 허용). 공백 정리를 escape 치환보다 먼저 합니다(RFC 7950 §6.1.3). 이전에는 반대여서 `"a\n  b"`의 공백이 들여쓰기로 잘못 지워졌습니다.
- **enum 값**: 파생 type의 `enum`에 `value`를 다시 쓸 때 base와 같은지는 검사하지 않습니다(이름만 비교).
- **XPath 노출**: `SchemaSet::xpath`는 Rust API뿐입니다. CLI와 C/C++/Python/TypeScript 바인딩은 아직 없습니다.
- **`if-feature`**: 평가하지만 `refine`의 `if-feature`는 적용하지 않고 경고(`RefineIfFeatureIgnored`)만 냅니다. feature 선택은 Rust API(`set_features`)로만 합니다. CLI 옵션과 C/C++/Python/TypeScript 바인딩은 아직 없습니다.
- **모듈 revision**: 모듈을 이름으로만 구분합니다. 같은 모듈의 다른 revision을 import해도 먼저 로드된 것을 씁니다.
- **leafref namespace**: typedef 안의 leafref 경로에서 접두사를 무시하고 로컬 이름만 비교합니다.
- **leaf-list 중복**: config false leaf-list에서도 중복 값을 허용하지 않습니다(YANG 1.1은 허용).
- **enum/bits 부분 집합**: 파생 type의 `enum`/`bit`가 base의 부분 집합인지 검사하지 않습니다.
