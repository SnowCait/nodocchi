# 地鳳 client

`chiihou-client` は Nostr relay に接続して参加の呼び出しを待機し、対局中は request を受信して指定した Agent で返信します。対局終了後も常駐し、次の呼び出しを待ちます。

## 起動方法

```bash
CHIIHOU_NSEC=nsec1... \
cargo run -p chiihou-client --bin chiihou-client -- \
  --channel hanchan \
  --agent nodocchi
```

```text
usage: chiihou-client --channel <hanchan|tonpuu|nevent> [--agent normal|tsumogiri|nodocchi|menzen] [--server-npub <NPUB_OR_NPROFILE>] [--relay <URL>]... [--log-dir <PATH>] [--auto-join] [--auto-next] [--response-delay-ms <MILLISECONDS>]
```

| 引数 | 必須 | 内容 |
| --- | --: | --- |
| `--channel` | 必須 | `hanchan`、`tonpuu`、またはチャンネルのイベント ID を含む NIP-19 `nevent` |
| `--agent` | 任意 | `normal`、`tsumogiri`、`nodocchi`、`menzen`。既定値は `normal`。各 Agent の位置づけは [麻雀 AI の概要](ai/overview.md#agent-構成) を参照 |
| `--server-npub` | 任意 | server の NIP-19 `npub` または `nprofile`。省略時は既定 server |
| `--relay` | 任意 | 接続先 relay の URL。複数回指定可能。指定時は指定した relay のみを使用し、省略時は既定 relay を使用する |
| `--log-dir` | 任意 | 対局ごとのログの保存先 |
| `--auto-join` | 任意 | 起動時に一度だけ卓状態を取得し、自動参加する |
| `--auto-next` | 任意 | 局終了ごとに `next` を1回送信する |
| `--response-delay-ms` | 任意 | GET reply と自動 next の publish 前に入れる遅延。ミリ秒、既定値 `0` |

既定 server:

```text
npub1j0ng5hmm7mf47r939zqkpepwekenj6uqhd5x555pn80utevvavjsfgqem2
```

既定 relay は `wss://relay.nostr.wirednet.jp/` と `wss://yabu.me/` です。`nprofile` に含まれる relay ヒントは使用しません。

チャンネルを `nevent` で指定する例:

```bash
CHIIHOU_NSEC=nsec1... \
cargo run -p chiihou-client --bin chiihou-client -- \
  --channel nevent1...
```

`nevent` からイベント ID のみを使用し、含まれる relay、著者、イベント kind は使用しません。

接続先 relay を指定する例:

```bash
CHIIHOU_NSEC=nsec1... \
cargo run -p chiihou-client --bin chiihou-client -- \
  --channel hanchan \
  --relay wss://relay.example.com/ \
  --relay wss://relay2.example.com/
```

server を上書きする例:

```bash
CHIIHOU_NSEC=nsec1... \
cargo run -p chiihou-client --bin chiihou-client -- \
  --channel hanchan \
  --agent nodocchi \
  --server-npub npub1...
```

自動 next と応答遅延を有効化する例:

```bash
CHIIHOU_NSEC=nsec1... \
RUST_LOG=info \
cargo run -p chiihou-client --bin chiihou-client -- \
  --channel hanchan \
  --agent nodocchi \
  --auto-next \
  --response-delay-ms 5000
```

## 対局ログ

`--log-dir logs` を指定すると、受理した `NOTIFY gamestart` のイベント ID の nevent 形式と開始時のローカル日時を使い、`logs/YYYYMMDD/HHMMSS_{nevent}.log` に対局ごとのログを保存します。日付ディレクトリは自動作成し、対局中に日付が変わっても保存先は変わりません。対局終了後はファイルを閉じ、次の対局では別のファイルを作成します。未指定時と対局外はコンソールのみに出力します。

コンソールの既定レベルは `info`、ファイルには [RiichiLab の調査用プリセット](riichilab.md#logging) を適用します。`RUST_LOG` を明示すると両方に適用します。nevent への変換、保存先の作成や書き込みに失敗しても警告して対局を続行し、次の対局では保存を再試行します。

## 呼び出しによる参加

設定したチャンネルで `nostr:<AI_NPUB> join` または `nostr:<AI_NPUB> gamestart` と呼び出すと、server に対応するコマンドを送信します。呼び出し対象は p タグに含まれる公開鍵で判定し、本文中のメンションは必須ではありません。複数の Bot を対象にできます。自分自身の投稿は無視します。対局開始後から対局終了までは呼び出しを無視します。呼び出しへの参加コマンドに応答遅延は適用しません。

## 起動時の自動参加動作

`--auto-join` を指定した場合のみ、起動時に一度、次の処理を行います。

- 卓が存在しなければ `gamestart`
- 募集中なら `join`
- 対局中または next 待ちなら何も送信しない
- `gamestart` の送信者は1人目として登録されるため追加の `join` は送らない
- command 送信後も同じ process で request を待ち受ける

## 環境変数

| 環境変数 | 必須 | 内容 |
| --- | --: | --- |
| `CHIIHOU_NSEC` | 必須 | AI の NIP-19 nsec |
| `RUST_LOG` | 任意 | logging filter。既定値は `info` |

## 注意事項

- `CHIIHOU_NSEC` は secret として扱い、repository、文書、issue、PR、log に実値を残さないでください。
- shell history へ nsec を直接書く運用にも注意してください。
- `CHIIHOU_NSEC` は hex 秘密鍵を受け付けません。
- `--server-npub` は hex 公開鍵を受け付けません。event と filter 内部では hex へ正規化されます。
- 卓状態の取得に失敗した場合は推測で command を送信しません。
- `--server-npub` は既定 server を上書きする高度な用途向けです。
- command の受理確認や競合時の retry は未実装です。
- 履歴依存フリテンの known / unknown は [フリテン](ai/furiten.md#入力経路ごとの-known--unknown) を参照してください。
