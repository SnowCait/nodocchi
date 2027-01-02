# RiichiLab client

`riichilab-client` で RiichiLab に接続します。

```text
usage: riichilab-client [validate|ranked] [--agent normal|tsumogiri|nodocchi|menzen] [--log-dir <PATH>] [--capture] [--repeat <N> (ranked only)]
```

## 接続モード

`validate` は validation 用 endpoint、`ranked` は ranked play 用 endpoint に接続します。argument を省略した場合は `validate` として扱います。ranked play には RiichiLab 上で active な bot が必要です。

```bash
cargo run -p riichilab-client --bin riichilab-client -- validate
cargo run -p riichilab-client --bin riichilab-client -- ranked
```

## ランク戦の連戦

`ranked --repeat <N>` を指定すると、1プロセスで合計 N 対局を順番に実行します。N は1以上の整数で、未指定なら従来どおり1対局です。有効なのは ranked モードのみです。

```bash
cargo run --release -p riichilab-client --bin riichilab-client -- \
  ranked --agent nodocchi --log-dir logs/riichilab --capture --repeat 10
```

各対局の開始時に現在の対局番号と総回数を表示します。`end_game` を受信した場合のみ接続を終了して次の対局に進みます。途中切断や接続エラーが発生した場合は連戦を停止し、自動でリトライしません。`end_game` を受信せず接続が正常終了した場合も、`--repeat` 指定時は完了済み対局数と指定対局数を示して非ゼロの終了コードを返します。未指定時と validation の終了動作は従来どおりです。対局状態・ログ・capture は対局ごとに独立しています。

## Agent の指定

`--agent nodocchi` は打牌・副露・リーチ・押し引き・防御・カンなどを統合して判断する実戦用エージェント `NodocchiAgent`、`--agent menzen` は `NodocchiAgent` と同じ基本判断を使いながらチー・ポン・明槓など門前を崩す鳴きを行わない `MenzenAgent` を使用します。`--agent normal` は単純 baseline の `NormalAgent`、`--agent tsumogiri` はツモ切り baseline の `TsumogiriAgent` です。`--agent` を省略した場合は環境変数 `MAHJONG_AGENT` を同じ名前で読み、それも未指定なら `NormalAgent` です。各 Agent の位置づけは [麻雀 AI の概要](ai/overview.md#agent-構成) を参照してください。

```text
--agent normal
--agent tsumogiri
--agent nodocchi
--agent menzen
```

validation の例:

```bash
RIICHILAB_BOT_TOKEN=... \
cargo run -p riichilab-client --bin riichilab-client -- \
  validate --agent nodocchi
```

ranked の例:

```bash
RIICHILAB_BOT_TOKEN=... \
cargo run -p riichilab-client --bin riichilab-client -- \
  ranked --agent nodocchi
```

`RIICHILAB_BOT_TOKEN` は secret として扱い、repository、文書、issue、PR、log に残さないでください。`ranked` は実戦 queue に入るため、validation と bot activation を確認してから実行してください。

## Logging

起動時の INFO log に、実行 binary を後から特定するための `version` (`CARGO_PKG_VERSION`) と `git_revision` (build 時の Git commit SHA) を記録します。Git repository でない環境や `git` が利用できない環境で build した場合は `git_revision=unknown` になります。

```text
starting riichilab-client version=0.1.0 git_revision=896a6ef94a00b45f4e14af6064f42439af150559
```

`RUST_LOG` を指定しない場合、console は接続・対局や各局の開始・対局結果などの進捗と WARN / ERROR を中心に表示します。request の受信・応答時間、action 送信・正常受理通知・副露・和了・流局・局終了の詳細な INFO log は console から除きます。`--log-dir <PATH>` を指定すると file 側には従来の詳細な INFO log と判断調査用 preset を記録します。`--log-dir` の有無によって既定の console 表示は変わりません。

| 出力先 | `RUST_LOG` 未指定時の filter |
| --- | --- |
| console | 全体 `info`（詳細な対局中 INFO を除く） |
| log file | 全体 `info`、agent decision `debug`、push/pull `debug`、通常打牌候補比較 `trace`、防御候補比較 `trace` |

通常の実戦調査では、次のように `--log-dir` を指定するだけで後から判断根拠を確認できます。

```bash
cargo run -p riichilab-client --bin riichilab-client -- \
  ranked \
  --agent nodocchi \
  --log-dir logs
```

investigation preset の target は既存 instrumentation の `bot_core::agent_decision=debug`、`bot_core::push_pull=debug`、`bot_core::discard_selection=trace`、`bot_core::defense=trace` です。`bot_core` 全体の trace は有効にしません。

判断ログは production selection が既に計算した exact evidence を記録します。現物などで production decision が exact model を必要としなかった場合は、ログのためだけに追加評価せず、R/T fields を unknown のまま残します。

`RUST_LOG` を明示した場合は特殊調査用の override として扱い、console と file の両方へその filter をそのまま適用します。この場合、investigation preset や console の詳細 INFO 除外は暗黙に追加しません。従来の INFO をすべて console で確認したい場合は `RUST_LOG=info` を指定します。

```bash
RUST_LOG=bot_core::push_pull=trace \
cargo run -p riichilab-client --bin riichilab-client -- \
  ranked \
  --agent nodocchi \
  --log-dir logs
```

各局の `start_kyoku` の INFO log には、server から提供された局開始時の全プレイヤーの点棒 (`scores`、seat index 順) を表示します。次局の開始時に前局の精算後の点棒、対局終了時の `end_game` で最終点棒を確認できます。

ランク戦の終了時には、`end_game` の INFO log に牌譜 URL (`https://riichi.dev/games/{game_uuid}`) を表示します。`--log-dir` が未指定でも console に表示し、指定した場合は通常 log にも記録します。validation は公開牌譜がないため URL を表示しません。対局終了前に切断された場合も URL は表示しません。

指定された directory の下に、`start_game` を受け取った時点のローカル日時と、RiichiLab が発行する `game_uuid` を使って保存します。日付 directory は自動生成され、対局中に日付が変わっても保存先は変わりません。通常 log は追記され、ANSI escape sequence を含みません。対局開始前の log は console のみです。`--log-dir` 未指定時は file を作成しません。

```text
logs/YYYYMMDD/HHMMSS_{game_uuid}.log
logs/YYYYMMDD/HHMMSS_{game_uuid}-slow.log
logs/YYYYMMDD/HHMMSS_{game_uuid}-capture.jsonl
```

slow log は slow request が初めて発生した時点で作成し、slow request がなければ作成しません。`slow request_action response` のみを記録し、investigation file filter や `RUST_LOG` に依存しません。正常終了までに slow request があった場合、検出件数と保存先の path を console へ WARN で通知します。件数は保存の成功を意味しません。

日付 directory の作成や各 file の作成・書き込みに失敗しても対局は続行します。console に警告し、その対局中は失敗した出力への再試行を行いません。他の出力は続行します。`game_uuid` が欠落・不正な場合やローカル日付を取得できない場合も、警告して対局を続行します。
### 送受信 action の照合

送信 action と server が適用した結果は、`RUST_LOG` を指定せず `--log-dir` だけで照合できます。

| log | 内容 |
| --- | --- |
| `request_action received` | event 解析後の request 処理開始時刻、`request_id`、合法 action 数、grace / bank / deadline |
| `action sent` | `request_id`、`request_action_id`、`actor`、`action_type`、`tile`、`tsumogiri` に加え、`response` へ WebSocket へ送信した JSON payload そのもの |
| `request_action response timing` | 通常応答の `request_id` と context / policy / serialize / send / total の各時間 (ms)。slow / deadline 超過時は既存の WARN / ERROR に同じ時間を記録する |
| `meld applied` | server から受信した chi / pon / daiminkan の `actor`、`target`、`pai`、`consumed` |

`request_action received` から応答 timing、`action_ack` の server 側の `elapsed_ms` を同じ `request_id` で照合できます。client 側の total は request 処理開始から応答送信・記録までで、受信前の待機や event 解析等は含みません。

`response` は送信直前の serialize 結果をそのまま記録するため、Chi / Pon / Daiminkan では `pai` と `consumed` を exact に確認できます。`MjaiAction` からの再構築ではありません。

```text
action sent request_id=Some(131) request_action_id=131 actor=Some(1) action_type="chi" tile=None tsumogiri=None response={"type":"chi","actor":1,"pai":"7p","consumed":["6p","8p"],"request_id":131}
meld applied actor=1 target=0 pai="7p" consumed=["5p", "6p"]
```

この2行を比較すると、送信した副露と server が実際に適用した副露が一致しているかを log だけで判定できます。

## Session capture

`--log-dir <PATH> --capture` を指定すると、1対局の protocol payload を JSONL で保存します。server から受信したイベントと、nodocchi が WebSocket へ送信した action の双方向を、client が観測した時系列順に記録します。保存した record は [`bot-scenario`](bot-scenario.md#riichilab-capture-の再生) で再生できます。

```bash
RIICHILAB_BOT_TOKEN=... \
cargo run -p riichilab-client --bin riichilab-client -- \
  ranked \
  --agent nodocchi \
  --log-dir logs \
  --capture
```

validation でも同じ option を使用できます。

```bash
RIICHILAB_BOT_TOKEN=... \
cargo run -p riichilab-client --bin riichilab-client -- \
  validate \
  --agent nodocchi \
  --log-dir logs --capture
```

| 項目 | 内容 |
| --- | --- |
| 形式 | JSONL。1行1 record の direction envelope |
| 単位 | 対局ごとに `start_game` の `game_uuid` を使った capture file 1つ |
| 保存対象 (server) | `MjaiEvent` が扱う受信イベントすべて。`start_game`、`start_kyoku`、`tsumo`、`dahai`、`chi`、`pon`、`daiminkan`、`ankan`、`kakan`、`reach`、`hora`、`ryukyoku`、`end_kyoku`、`request_action`、`action_ack`、`end_game`、`validation_result` |
| 保存対象 (client) | WebSocket へ送信した action payload |
| 保存内容 | 受信 / 送信した protocol payload そのもの |
| 順序 | client が観測した event / action の時系列順。`request_id` で並べ替えない |
| file | `--log-dir` 配下の `YYYYMMDD/HHMMSS_{game_uuid}-capture.jsonl`。大きな base64 observation を通常 log に混ぜない |
| 未指定時 | envelope 構築、clone、file I/O を含む capture 処理を行わない |

### record envelope

各行は `version`、`direction`、`event` を持つ envelope です。`event` は受信 / 送信した payload そのもので、`GameContext` や diagnostic からの再構築ではありません。

```json
{"version":1,"direction":"server","event":{"type":"request_action","request_id":123,"possible_actions":[{"type":"dahai","pai":"1m","tsumogiri":false}],"observation":"..."}}
{"version":1,"direction":"client","event":{"type":"reach","actor":1,"request_id":123}}
{"version":1,"direction":"server","event":{"type":"action_ack","request_id":123,"status":"accepted"}}
{"version":1,"direction":"server","event":{"type":"reach","actor":1}}
{"version":1,"direction":"server","event":{"type":"dahai","actor":1,"pai":"1m","tsumogiri":true}}
```

`direction` は `server` (受信) と `client` (送信) を区別します。`dahai`、`reach`、`hora` などの `type` は双方に現れるため、`type` だけから向きを推測しません。

client record は通常 log の `action sent` の `response=` と同じ、送信直前に serialize した payload です。`MjaiAction` からの再構築ではないため、Chi / Pon の `pai` と `consumed`、`request_id` は送信した値と完全に一致します。

`version` は capture schema の version です。旧形式 (1行がそのまま `request_action` の raw JSON) との後方互換は意図的に持たず、envelope の無い行は読みません。

### session semantics

capture file は `start_game` の受信時に作成し、同じ `start_game` から ranked は `end_game`、validation は `validation_result` までを記録します。既存 file がある場合は truncate し、別の対局の record を混ぜません。`--capture` には `--log-dir` が必要です。

対局ごとに分けた capture file は、まとめて [production latency 計測](bot-scenario.md#riichilab-capture-の-production-latency-計測) の入力にできます。

1対局中の record は順次追記されます。JSONL なので途中終了時も書き込み済み record を利用でき、`jq` などで絞り込めます。

```bash
jq -c 'select(.direction == "server" and .event.type == "request_action" and .event.request_id == 425)' logs/YYYYMMDD/HHMMSS_{game_uuid}-capture.jsonl
jq -c 'select(.direction == "client")' logs/YYYYMMDD/HHMMSS_{game_uuid}-capture.jsonl
```

書き込みは通常 log と同じ non-blocking writer を使い、request deadline より capture I/O を優先しません。buffer overflow 時は応答を遅らせる代わりに record を落とし、件数を warning log に出します。capture file を作成・書き込みできない場合は警告し、その対局中の capture だけを停止します。

### 局の時系列を追う

同じ file に request と応答と結果が並ぶため、1局を次の時系列として追えます。

```text
start_kyoku
  → server request_action
  → client action
  → server action_ack
  → server reach / dahai / 副露
  → server hora / ryukyoku
end_kyoku
```

capture record には `NodocchiDecisionDiagnostic`、`RonOpportunityDiagnostic`、`ReachDamatenComparisonDiagnostic` などの bot-core diagnostic を埋め込みません。これらは同じ `request_action` の observation から replay / offline analyzer 側で再計算します。capture は protocol の観測記録に限定し、agent の diagnostic とは密結合させません。

この双方向 capture により、[Ron opportunity](ai/discard-selection.md#ron-opportunity-structural-facts-only) の structural facts と、実戦でその後に発生した opponent の `dahai` / `hora` / `ryukyoku` を offline で対応付けられます。Ron probability の推定や dataset 化は今後の課題で、現時点では実装していません。

capture は実戦局面を発見・調査する入口です。原因を特定した後は必要な局面を `bot-scenario` の JSON scenario に落とし、恒久的な回帰 fixture としてください。詳しい使い分けは [bot-scenario の capture replay](bot-scenario.md#fixture-との使い分け) を参照してください。
