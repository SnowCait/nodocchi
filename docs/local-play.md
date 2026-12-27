# ローカル対局

RiichiEnv の Rust エンジンを使い、RiichiLab に接続せずに4人打ち半荘を実行できます。トークンは不要です。各席の Agent は RiichiLab client と同じ局面変換、イベント履歴、合法 action および判断 policy を利用します。

## 実行

```powershell
cargo run --release -p riichilab-client --bin local-play -- --log-dir logs/local
```

すべての席が `nodocchi` になります。席ごとに Agent を指定することもできます。

```powershell
cargo run --release -p riichilab-client --bin local-play -- --seed 42 --agents nodocchi,normal,menzen,tsumogiri --log-dir logs/local-mixed
```

- `--seed`: 山を再現する seed。省略時はランダムな 64-bit seed を生成します。同じバージョン・seed・席ごとの Agent 構成で同じ対局を再現できます。
- `--agents`: 開始時の東・南・西・北（seat 0〜3）の順に4つの Agent 名を指定します。省略時はすべて `nodocchi`。利用可能な Agent は [RiichiLab client](riichilab.md#agent-の指定) と同じです。
- `--log-dir`: 省略可能。指定時は座席別 capture を保存します。

使用する seed は対局開始時に stderr に表示し、ログにも記録します。`--log-dir` の有無にかかわらず、各局の開始・終了時に場風・局番号・本場・現在の点棒を stderr に表示します。対局終了時に stdout に seed、Agent 構成、最終点棒、順位、Git revision の JSON を1行出力します。点棒・順位は開始時の座席順で、同点は座席番号が小さい方を上位とします。

対局は riichienv-core の4人半荘・既定の Tenhou ルールで実行します。ローカル対局は RiichiLab の時間制限やマッチメイキング、レーティングを再現するものではありません。

## 調査用ログ

`--log-dir logs/local` を指定した場合、`seed-seat-0-capture.jsonl` から `seed-seat-3-capture.jsonl` までの4ファイルと、`seed-decisions.log` を作成します。既存ファイルは上書きしません。同じ seed を再実行する場合は別の directory を指定してください。

判断ログには各 request ID・席・Agent と、既存の判断調査用 logging preset による policy のログを記録します。`RUST_LOG` を指定すると filter を上書きできます。

各 capture は既存の RiichiLab capture と同じ envelope 形式を使い、その席から見えるイベント、実際の観測・合法 action・応答を記録します。別の席の手牌・自摸牌は観測に含めません。

```powershell
cargo run --release -p bot-scenario -- --riichilab-capture logs/local-mixed/42-seat-0-capture.jsonl --request-id 1
```

request ID は capture 内の `request_action` に記録されます。全席で一意の番号を付けるため、席によって欠番があります。

capture replay は局の開始からのイベントと応答をもとに実行時の履歴を復元します。異なる revision で再生する場合や履歴が欠落している場合は実行時の判断と一致するとは限らないため、判断ログも参照してください。
