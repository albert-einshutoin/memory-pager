# Memory Pager

ローカルのログやメモから、モデルに渡す引用と出典を取り出すツールです。QZT が原本の保存と検証を担い、Memory Pager が検索と引用の選択を担います。回答の生成や事実認定は行いません。

[1.18 GB の復旧試験、30m と 130m の比較、配布物の検証結果](docs/eval/acceptance.md)

## まず手元のサンプルを検索する

配布ファイルを使う場合、別に受け取った信頼できる SHA-256 と照合してから展開します。macOS では実際のファイル名に合わせて `shasum -a 256 -c NAME.tar.gz.sha256` と `tar -xzf NAME.tar.gz` を順に実行してください。展開先で `shasum -a 256 -c SHA256SUMS` を確認し、`mp=./memory-pager` を設定して下の `work=` から始めます。配布物は未署名です。モデルを後で取得する場合は `export MEMORY_PAGER_BIN="$PWD/memory-pager"` を設定します。

ソースからのビルドには Rust 1.94 以降が必要です。初回ビルドでは固定した依存パッケージを取得します。検索時の外部通信はありません。

```sh
cargo build --release --locked --no-default-features --bin memory-pager
mp=target/release/memory-pager
work=$(mktemp -d)
"$mp" --store "$work/notes" ingest tests/fixtures/corpus --embedder none
"$mp" --store "$work/notes" context 'キャッシュの複製遅延は何秒だった？' --budget-tokens 600
"$mp" --store "$work/notes" query 'disk full' --json
"$mp" --store "$work/notes" verify
```

「41 秒」を含む日本語メモと出典が表示されます。`query --json` の `hits[0].evidence` を JSON ファイルとして保存すると、`verify ref.json` で原本と再照合できます。短縮表示だけでは再検証できません。

## 大きな原文を版ごとに検索する

複数ファイルを更新しながら使う場合は、新しい専用ディレクトリで
`collection` を使います。各ファイルは 1 バイト〜2 GiB の UTF-8 が対象です。
下の例では `jq` を使って、更新前に保存した引用を更新後に再検証します。

```sh
root="$work/collection"
printf 'approval not recorded\n' > "$work/vote.txt"
pin=$("$mp" --store "$root" collection create vote "$work/vote.txt" | jq -er .catalog_blake3)
"$mp" --store "$root" --expected-catalog-blake3 "$pin" collection search approval |
  jq -e '.hits[0].evidence' > "$work/ref.json"
printf 'approval withdrawn\n' > "$work/vote.txt"
pin=$("$mp" --store "$root" --expected-catalog-blake3 "$pin" collection update vote "$work/vote.txt" | jq -er .catalog_blake3)
"$mp" --store "$root" --expected-catalog-blake3 "$pin" collection verify < "$work/ref.json"
```

旧版の引用は `verified:true`、`current:false` です。書き込みごとに返る
`catalog_blake3` は、信頼できる場所に別途保管してください。同様に
`collection add ID FILE` で追加、`collection delete ID` で論理削除できます。
`collection search --all 語句` は現行版の全一致を順次返します。終了コードと
最終行の総数を確認してください。`collection rotate 新規ディレクトリ` は現行版だけを
別に保存します。旧版の再検証には元のディレクトリとそのハッシュが必要です。

意味検索を使う場合はモデルを用意し、作成時に `--embedder potion-base-8M`、
検索時に `--semantic` を指定します。追加の `--hierarchical` は実験的な近似検索です。
[常駐APIとMCP](docs/agent-api.md#archive-collection-sessions)からも使えます。

## 大きなファイルを検索して一部だけ復元する

最大 2 GiB の UTF-8 ファイルを、全体をメモリに載せずに QZT と検索索引へ変換できます。
上の `mp` を使います。保存先は通常の文書ストアと分けてください。

```sh
archive=$(mktemp -d)
printf 'cache ready\nworker finished\n' > "$archive/log.txt"
"$mp" --store "$archive/data" archive build "$archive/log.txt"
"$mp" --store "$archive/data" archive search 'worker'
"$mp" --store "$archive/data" archive search --all 'worker'
"$mp" --store "$archive/data" archive read 12 6
```

最後のコマンドは先頭から 12 バイト目を起点に 6 バイト分の `worker` を返します。
位置は 0 始まりです。大文字小文字を区別した 4〜4,096 バイトの部分一致検索です。
通常の検索で `stop_reason` がある場合は途中で打ち切っています。全件取得には
`--all` を使います。重なる一致も先頭から順に 1 件ずつ JSON Lines で出力します。
終了コードが 0 で、最終行の `summary.hits` が受け取った件数と一致することを確認してください。
作成時の `catalog_blake3` を別に保管し、
検索・復元時に `--expected-catalog-blake3 HEX` で指定できます。
新しいアーカイブは索引をページ単位で圧縮します。既存の v1 はそのまま検索・復元できます。
大きなファイルでは `archive build --compact FILE` で圧縮を強め、チャンクの目標を
512 KiB にできます。標準の 64 KiB より部分復元の展開量が増える場合があります。
既存の大きなチャンクを細かくするには、検証済みの原文から別のディレクトリに作成し、
索引と検証用ハッシュを更新します。[計測方法と制約](docs/eval/archive.md#parallel-qzt-decoding)も参照してください。

作成時の `catalog_blake3` と原本全体の `qzt_blake3` を別に保管します。前者を `catalog_pin`、後者を `qzt_pin` に設定すると、次の1行目で v2 索引を復旧できます。カタログも失った場合は2行目で QZT 原本から別の保存先を作成し、新しいカタログのハッシュを保管してください。

```sh
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" archive reindex
"$mp" --store "$archive/new" archive import "$archive/data/evidence.qzt" --blake3 "$qzt_pin"
```

[実データの測定結果と上限](docs/eval/archive.md)も参照してください。

### 複数の検索語で全件取得する

```sh
printf '%s\n' '["worker","cache","missing"]' | "$mp" --store "$archive/data" archive batch
```

標準入力に1〜64個の検索語をJSON配列で渡します。各検索語は4〜4,096バイト、入力全体は2 MiBまでです。
候補ブロックをまとめて読み、同じQZTチャンクの展開結果を共有します。
各行の `query_index` は0始まりの入力位置、`hit` は検証済みの一致箇所です。
検索語ごとに原文の順序を保ち、重複した検索語も区別します。この例の最終行の `summary.hits` は `[1,1,0]` です。
終了コード、カタログのハッシュ、検索語ごとの件数を確認し、途中で失敗した出力は破棄してください。

### 大きなアーカイブに自然言語で質問する

前の例で保管した `catalog_pin` とモデル対応バイナリを使います。
配布用バイナリを使う場合はビルドを省略できます。意味検索用の索引を追加し、
QZT原本、カタログ、完全一致検索用の索引はそのまま保ちます。

```sh
cargo build --release --locked --bin memory-pager
export MEMORY_PAGER_MODELS="$HOME/.cache/memory-pager/models"
MEMORY_PAGER_BIN="$mp" scripts/fetch-model.sh potion-base-8M "$MEMORY_PAGER_MODELS"
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" archive index-semantic
```

出力の `index_blake3` をストアの外で保管し、`semantic_pin` に設定します。

```sh
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" \
  archive semantic --index-blake3 "$semantic_pin" 'Which task completed?'
```

英語では既定の `potion-base-8M` を使います。日本語の文書では取得するモデルを
`ruri-v3-30m` に変更し、索引作成と検索の両方に `--embedder ruri-v3-30m` を指定します。
質問を省くと標準入力から1行につき1つのJSON文字列を受け付けます。
引用した原文のバイト列は検証済みです。順位は近似なので、質問の根拠になるかは原文を確認してください。
[計測結果と検索の制約](docs/eval/archive.md#semantic-retrieval)も参照してください。

### 既存の意味検索にディスク転置索引を追加する

大きなアーカイブで固有名詞や空白のない日本語を探す場合、QZIで候補を絞れます。
既存のベクトル索引を再利用できます。構築中は作業用ディスク領域と多数の
ファイルを開ける環境が必要です。[容量と上限](docs/eval/archive.md#disk-qzi)を確認してください。

```sh
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" archive index-qzi
```

返された `qzi_root_blake3` をストアの外に保管し、`qzi_pin` に設定します。
検索でこの値を指定するとQZIを使います。読んだ索引に破損があれば検索を中止します。
新規作成時はベクトル索引とQZIを個別に圧縮します。従来のハッシュも使えます。
移行時は新旧両方の容量を確保し、各索引を再作成して検証後にハッシュを切り替えてください。
検索結果の `vector_read_bytes` は質問ごとに読み込んだベクトル索引のバイト数です。
全ページ検索ではヘッダーを含みます。選択検索で起動時に一度だけ読むディレクトリのサイズは
`routes_open_bytes` に分けて記録します。

```sh
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" \
  archive semantic --index-blake3 "$semantic_pin" --qzi-root-blake3 "$qzi_pin" 'Which task completed?'
```

QZIと作成途中のファイルには、原文に含まれる文字列や位置の情報が残ります。
原文と同じアクセス制限を設けてください。

### ベクトル索引の一部だけを読む

既存のベクトルを意味が近いもの同士でまとめ、別の索引ファイルを作れます。
質問と各ページの類似度に応じて、読み出すページ数を全体の約3分の1から半分まで変えます。
既存のクラスタ化済み索引はそのまま使えます。
同じ引用内の別の箇所が採点され、複数の結果として返ることがあります。
[Wikipedia 1.18 GBの新規40問](docs/eval/archive.md#scored-passage-retrieval)では、
旧版・新版とも全問で上位5件の採点本文（最大480バイト）に正解範囲が収まりました。
過去167問では156件から160件に改善しました。検索時間の中央値は3回とも短縮しましたが、
P95は3回中2回悪化しました。
BEIR SciFactでは文書Recall@5を70.65%に維持し、中央値が26.37 msから20.18 msに短縮しました。
クラスタ化した索引ファイルは元のベクトル索引より22.3%大きくなります。
構築時に全ベクトルを検証します。原文の再埋め込みは不要です。

```sh
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" \
  archive index-routes --index-blake3 "$semantic_pin"
```

出力の `routes_blake3` をストアの外に保管し、`routes_pin` に設定します。

```sh
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" \
  archive semantic --index-blake3 "$semantic_pin" --routes-blake3 "$routes_pin" \
  --qzi-root-blake3 "$qzi_pin" 'Which task completed?'
```

QZIの指定は任意です。選択時は近似検索の候補や順位が変わり、読まなかった
ページの破損は検出できません。元の索引を全ページ検証して採点する場合は
`--routes-blake3` を省略します。[選択方法](docs/eval/archive.md#selective-vector-reads)と
[計測結果](docs/eval/archive.md#evaluating-selective-reads)も参照してください。

## 言い換えで探す

Apple Silicon では `cargo build --release --locked --features accelerate --bins`、その他の環境では `cargo build --release --locked --bins` を先に実行します。

```sh
export MEMORY_PAGER_MODELS="$HOME/.cache/memory-pager/models"
export MEMORY_PAGER_BIN="$PWD/target/release/memory-pager"
scripts/fetch-model.sh ruri-v3-130m "$MEMORY_PAGER_MODELS"
store=$(mktemp -d)
"$MEMORY_PAGER_BIN" --store "$store" ingest tests/fixtures/corpus
printf '%s\n' '"ストレージの空きがなくなった"' '"契約更新の違約金はいくらですか"' |
  "$MEMORY_PAGER_BIN" --store "$store" batch --budget-tokens 600
```

`batch` は1行に1件の JSON 文字列を受け取り、モデルを再利用します。実行中は開始時点のストアを参照し、期限は検索ごとに確認します。更新や論理削除の後はプロセスを起動し直してください。入力や検証でエラーが出ると、その行で停止します。30m へ変更するときは、先に同じ取得スクリプトで `ruri-v3-30m` を取得してから `reindex --embedder ruri-v3-30m` を実行します。

## 結果を判断する

| `status` | 読み方と次の操作 |
| --- | --- |
| `evidence` | 原本と一致する引用があります。質問に答えられるかは内容を確認してください。 |
| `ambiguous` | 複数の異なる行で同じ語が順に一致しました。時刻・ホスト名・ID を補います。 |
| `unknown` | 採用できる根拠がありません。記録が存在しないという判定には使えません。 |
| `candidate_limit` | 探索上限までに根拠が見つかりませんでした。識別子の前後を補うか、引用候補の上限なら `--max-candidates` を増やします。 |
| `insufficient_budget` | 引用が収まりません。予算を増やします。 |

空の質問、長すぎる入力、モデル不一致、破損はエラーです。`possible_record_gap` は記録の欠落を示唆する表現への注意です。否定や条件を含む前後の記載を確認してください。

`AB-12` のような識別子の一部は、大文字・小文字や記号を原文と同じにして検索します。lexical と hybrid は検証した原文で連続して一致する箇所だけを採用します。結果がある場合も `candidates_capped` が真なら候補を調べ切れていません。

`INFO worker 123 paused` のようなログは `INFO worker paused` でも探せます。lexical と hybrid は、数字を含む項目を除き、残りの語順と記号が一致する原文の行を優先します。対象は英字を含む項目が2つ以上ある ASCII の検索語です。同じ文面が繰り返される場合は、時刻や ID を加えて絞り込んでください。複数の候補を調べるには `--selection all` と大きめの予算を指定します。[部分一致の評価結果](docs/eval/product.md#partial-log-messages)も参照してください。

`context --json` の `rendered` が予算を適用した文字列です。既定は UTF-8 バイト数、`--token-counter chars` は Unicode スカラー数、`--tokenizer PATH` は受け手のローカル tokenizer.json によるトークン数です。指示文、質問、特殊トークン、回答枠、JSON 全体は別に見積もります。

既定の `focused` は最大3件です。複数資料の調査は `--selection diverse`、予算を増やしても先頭の選択を維持する場合は `prefix`、弱い候補も含めて確認する場合は `all` を指定します。`--stop-on-verbatim` は本文に検索語全体が含まれた時点で止まるため、同じ語を含む別の資料で止まることがあります。

## ツール出力を保存して送信量を抑える

先ほどの `mp` を使います。実行履歴ごとに専用の保存先を用意します。

```sh
log=$(mktemp -d)
printf '%s\n' '{"call":{"key":"test-1","command":"cargo test","exit":1},"output":"テスト失敗"}' |
  "$mp" --store "$log" record
printf '%s\n' '[{"role":"user","content":"原因は？"},{"role":"tool","key":"test-1","content":"テスト失敗"}]' |
  "$mp" --store "$log" compact --budget-chars 200
"$mp" --store "$log" history --contains '失敗'
"$mp" --store "$log" recall test-1 --chunk 0
```

`record` はコマンドを実行せず、渡された内容を保存します。同じキーでの再試行は
呼び出し情報と出力が一致した場合だけ成功します。`compact` は保存済みの出力を
`[exit=1 recall test-1]` に置換し、最終 JSON 全体が上限を超えた場合は出力しません。
短い出力では置換後の方が長くなる場合があります。実際のモデルのトークン上限は
ホスト側で確認してください。`history` で一覧を確認でき、`recall` は 0 番から
最大 1,024 文字ずつ返します。秘密情報は保存前に除いてください。

[履歴の上限と復旧](docs/DESIGN.md#tool-history) · [OneComp との測定条件と結果](docs/eval/compaction.md)

## 更新と復旧

- `resolve ID [別のID ...]` で同じ事柄に関する文書の履歴と有効な原文を照合します。全文が異なる場合は `conflict` として両方の出典を保持します。保存済みの引用は `verify ref.json` の `verified` で原文との一致、`current` で現在も有効かを確認できます。
- [JSON Lines API・エージェント・MCP の使い方](docs/agent-api.md)では、固定したカタログで検索と再検証を繰り返せます。サンプルは `python3 examples/agent.py --binary "$mp" --store "$work/notes" --pin "$pin" --query '複製遅延は何秒だった？'` で実行できます。`pin` に取り込み時のカタログのハッシュを指定してください。
- `info` で文書 ID と履歴を確認し、`add DIR` で追加します。単一ファイルの更新は `update FILE --doc-id ID` で既存の対象を指定します。ディレクトリの更新は相対パスが ID です。
- `delete ID` と `--expires-at UNIX秒` は検索対象から外します。**過去の原本とバックアップには残ります。** 非公開の保存先を使い、取り込み前に入力を確認してください。ドットで始まる名前などの自動除外と `--exclude 名前` だけで全ての秘密情報を検出することはできません。
- v3 のカタログと QZT 原本が正常なら、索引が古い場合や破損・欠損している場合も `backup NEW` で全原本とカタログをコピーできます。保存済みの引用は復元先でもすぐに `verify ref.json` で照合できます。検索とストア全体の `verify` には索引の再作成が必要です。
- 最新の信頼できる `catalog_blake3` を別に保管し、読み取り時、履歴への追記時、再索引時に `--expected-catalog-blake3 HEX` で入力カタログを照合できます。たとえば `memory-pager --store NEW --expected-catalog-blake3 HEX reindex --embedder none` の後に `memory-pager --store NEW verify` で全体を検証し、新しいハッシュを保管します。ベクトルも復元する場合は `none` をモデル名に置き換えます。
- **v3 ストアの更新**では、トークナイザーが同じでも `MPG1` 導入前の索引は再作成が必要です。旧トークナイザー `unicode-cjk-pairs-id-v2` も同じ手順で更新できます。`memory-pager --store STORE reindex --embedder none` を実行し、ベクトルも必要なら `none` をモデル名に置き換えてください。QZT 原本は変わりません。`memory-pager --store STORE verify` で検証し、別途保管しているカタログのハッシュを更新します。
- v2 は `memory-pager --store NEW migrate OLD --embedder none` で別の保存先へ移行します。Document Index 付きの既存 QZT には `memory-pager --store NEW import FILE --blake3 HEX --embedder none` を使います。検証値は信頼できる経路から取得します。

[設計と上限](docs/DESIGN.md) · [実測と再現手順](docs/eval/product.md) · [English](README.md)
