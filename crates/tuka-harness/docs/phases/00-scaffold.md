# P00 · 可独立构建的库与跟进手册

**目标**：让新接手者无需聊天记录就能复现首批检查、定位下一任务。不创建业务 API、示例、Provider、比较器或根 Workspace，不运行 Go、触碰旧库或修改提示词。

## 前置与设计

无阶段依赖。先查[根指导](../../../../AGENTS.md)及目标目录的分层规则和 Git 状态。核对 [Go 清单](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/go.mod)及[独立压缩模块](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact/go.mod)；当前工作树不等于正式对照版本。使用局部 `Cargo.toml` 和 `Cargo.lock`，`src/lib.rs` 仅说明边界和禁止 unsafe。忽略规则仅 `/target/`。所有新增内容只在本 crate；若已存在冲突文件先核对，不覆盖。

## 交付清单

- [x] P00-T01 核对指导、已有路径、工作树和调研版本，分开记录未提交候选变化。
- [x] P00-T02 建立 2024 edition、`publish=false` 的无依赖 library，检查锁文件和元数据。
- [x] P00-T03 写导航、首批 13 页阶段设计、架构、决策门、状态和证据规范；无空模板阶段。
- [x] P00-T04 将 Go 种子案例、额外模块和测试缺口写入[矩阵](../GO-PARITY.md)，链接对应阶段，标记未运行。
- [x] P00-T05 完成以下检查，保留首份报告，更新台账和 P01-T01 的交接信息。

## 复现与退出

从 `crates/tuka-harness/` 运行；首次创建锁文件使用 `cargo generate-lockfile --offline`，后续验证不重新生成。

```sh
cargo metadata --no-deps --format-version 1 --locked
cargo fmt --all -- --check
cargo check --locked --all-targets
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
RUSTDOCFLAGS='-D warnings' cargo doc --locked --no-deps
git check-ignore -v target/doc/tuka_harness/index.html
git status --short --untracked-files=all -- .
git diff --check -- .
```

`DOC-001`：metadata 仅有本地 lib、无依赖，以上检查成功；没有功能测试就记 0。`DOC-002`：只读遍历文档检查相对链接与锚点、00–12 与插入阶段 05A 是否齐全、依赖无环、ID 唯一和双向引用、已勾选数与台账及证据一致，并检查未跟踪文件末尾空白。断链、阶段虚假完成或 `target/` 被纳入版本控制均不通过。两项为本阶段本地检查，不是 Go 差分案例。

**回退**：若验证失败，留在本阶段修正新增文件。独立库没有接入现有构建，不需要回滚任何应用或用户改动。

## 交接

[当前进度](../STATUS.md) · [已验证范围 P00-R01](../evidence/P00-R01.md)。正式 Go 版本未定；下一项是 [P01-T01](01-go-baseline.md)，不把工作树改动归到 HEAD。

## 文档一致性复查

从 `crates/tuka-harness/` 运行下列只读检查。它核对结构和引用，不解释用例语义，也不运行 Go。阶段页使用顺序任务号；插入阶段用大写后缀 ID（如 `P05A`）和小写文件前缀（`05a-`），不改变既有编号；跨阶段引用行为用例时通过矩阵或链接说明，不将别阶段的用例重复归入本阶段。

```sh
python3 - <<'PY'
from pathlib import Path
from graphlib import TopologicalSorter
import re

docs = Path('docs')
pages = [Path('README.md'), *docs.rglob('*.md')]
links = tests = 0
for page in pages:
    text = page.read_text()
    assert text.endswith('\n') and not re.search(r'[ \t]+$', text, re.M), page
    body = re.sub(r'^```.*?^```', '', text, flags=re.M | re.S)
    for label, url in re.findall(r'\[([^\]]+)\]\(([^)]+)\)', body):
        name, _, anchor = url.partition('#')
        dest = page.parent / name if name else page
        assert dest.exists(), (page, url)
        if anchor:
            target = dest.read_text()
            heads = re.findall(r'^#+ (.*)$', target, re.M)
            assert f'id="{anchor}"' in target or anchor in heads, (page, url)
        if label.startswith('Test') and name.endswith('_test.go'):
            assert f'func {label}(' in dest.read_text(), (url, label)
            tests += 1
        links += 1

def table(name, pattern, width):
    rows = {}
    for line in (docs / name).read_text().splitlines():
        match = re.match(pattern, line)
        if match:
            key = match[1]
            cells = [cell.strip() for cell in line.strip('|').split('|')]
            assert key not in rows and len(cells) == width, line
            rows[key] = cells
    return rows

phases = sorted((docs / 'phases').glob('*.md'))
status = table('STATUS.md', r'^\| \[(P\d\d[A-Z]?)\]', 7)
road = table('ROADMAP.md', r'^\| \[(P\d\d[A-Z]?) ', 4)
cases = table('GO-PARITY.md', r'^\| ([A-Z]+-\d{3}) ', 12)
expected = {f'P{i:02}' for i in range(13)} | {'P05A'}
assert len(phases) == len(expected) and set(road) == set(status) == expected
assert {p.name.split('-')[0].upper() for p in phases} == {k[1:] for k in expected}
assert sum(row[1] == 'in_progress' for row in status.values()) <= 1
dependencies = {'D1': ['P05'], 'D2': ['P07'], 'D3': ['P10'], 'D4': ['P12']}
tasks, used = set(), set()
for page in phases:
    phase = 'P' + page.name.split('-')[0].upper()
    row = status[phase]
    assert page.name.startswith(phase[1:].lower() + '-') and page.read_text().startswith('# ' + phase + ' ')
    assert page.name in row[0] and page.name in road[phase][0]
    assert row[3] == road[phase][1]
    dependencies[phase] = [] if row[3] == '—' else row[3].split('、')
    text = page.read_text()
    items = re.findall(r'^- \[([ x])\] (P\d\d[A-Z]?-T\d\d) ', text, re.M)
    assert len(items) >= 5 and len(items) == len(re.findall(r'^- \[', text, re.M)), page
    for j, (_, key) in enumerate(items, 1):
        assert key == f'{phase}-T{j:02}' and key not in tasks, key
        tasks.add(key)
    done = sum(mark == 'x' for mark, _ in items)
    assert row[2] == f'{done}/{len(items)}', phase
    if row[1] == 'done':
        assert done == len(items) and f'evidence/{phase}-R' in row[5]
    if row[4] != '—':
        assert (' ', row[4]) in items, row
    if phase != 'P00':
        ids = set(re.findall(r'\b[A-Z]+-\d{3}\b', text))
        assert ids and ids == {k for k, v in cases.items() if page.name in v[1]}, page
        used.update(ids)
assert used == set(cases)
orch = {k for k in cases if k.startswith('ORCH-')}
assert orch == {f'ORCH-{i:03}' for i in range(1, 16)}
for key in orch:
    row = cases[key]
    assert '[P05A]' in row[1] and row[4] == 'L1' and row[11] == '硬', key
    if key == 'ORCH-007':
        assert row[2].startswith('兼容：') and '不适用' not in (row[7], row[9]), key
    else:
        assert row[2].startswith('新增：') and row[7] == row[9] == '不适用', key
assert {'P05A', 'P06'} <= set(dependencies['P07'])
assert set(TopologicalSorter(dependencies).static_order()) == set(dependencies)
print(len(pages), 'pages;', links, 'links;', tests, 'Go references;',
      len(phases), 'phases;', len(tasks), 'tasks;', len(cases), 'cases')
PY
```
