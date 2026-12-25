# sharkdrop

自分と招待した人だけで使うファイル置き場。ShareX から上げて、Discord に埋め込みで出す。
Rust（axum）と SQLite の単一バイナリで、外部のサービスは要らない。

## できること

- ShareX からのアップロード（設定ファイル `.sxcu` は画面で作れる）
- ブラウザからのアップロード。ドラッグ、貼り付け、複数まとめて。分割して送るので 100MB を超えてもよく、通信が切れても続きから送る
- Discord の埋め込み。サイト名・作者・タイトル・説明・色を人ごとに変えられる
- 画像・動画・音声・テキスト・PDF をその場で表示。動画のシークに対応
- 写真と動画から位置情報などを消す
- 一覧、検索、削除リンク、表示回数、人ごとの容量上限
- 登録は招待リンクだけ（7日間、1回きり）

## 動かす

```bash
cp sharkdrop.toml.example sharkdrop.toml   # public_url と data_dir を直す
cargo build --release
./target/release/sharkdrop serve
./target/release/sharkdrop invite --admin  # 最初の管理者の招待リンクを出す
```

2人目からは「管理」の画面で招待する。

`bind` は必ずローカルのアドレスにして、Cloudflare Tunnel などを手前に置く。
ログインの連続失敗は `CF-Connecting-IP` で数えるので、直接公開すると偽装できてしまう。

## サーバーに置く

`deploy/` に、専用ユーザー `sharkdrop` で動かす systemd ユニットと、本番（f.aynm.dev）の設定がある。

| 置き場所 | 中身 |
|---|---|
| `/usr/local/bin/sharkdrop` | 本体 |
| `/etc/sharkdrop/sharkdrop.toml` | 設定 |
| `/srv/sharkdrop` | ファイル、サムネイル、DB（専用ディスク） |

Cloudflare Tunnel の `ingress` に、最後の `http_status:404` より前に足す:

```yaml
  - hostname: f.example.com
    service: http://127.0.0.1:8095
```

バックアップは `/srv/sharkdrop` をまるごと。動いたままなら、DB だけは
`sqlite3 sharkdrop.db ".backup copy.db"` で取る。

## API

`Authorization: Bearer <APIキー>` をつける。失敗したときは `{"error": "..."}` が返る。

| | |
|---|---|
| `POST /api/upload` | `multipart/form-data` の `file` を1つ。ShareX が使う |
| `POST /api/uploads` | `{"name", "size"}` で分割アップロードを始める。`id` と `chunk`（1回の大きさ）が返る |
| `PUT /api/uploads/{id}?offset=N` | 先頭から N バイト目以降を送る。途中で切れた回は捨てられる |
| `GET /api/uploads/{id}` | どこまで届いたか（`received`） |
| `POST /api/uploads/{id}/finish` | 完成させる |
| `DELETE /api/uploads/{id}` | やめる。放っておいても24時間で消える |
| `DELETE /api/files/{slug}` | ファイルを消す |

完成すると `url` `page_url` `raw_url` `thumb_url` `delete_url` が返る。

## 知っておくこと

- **ShareX から送れるのは1回100MBまで。** Cloudflare の Free / Pro の上限で、ShareX は分割して送れない
- **位置情報を消せない形式がある。** 消せるのは JPEG・PNG・WebP・MP4・MOV・M4A。HEIC と AVIF、128MB を超える画像はそのまま残り、上げたときに警告が出る。GoPro などが映像と並べて記録する GPS トラックも消えない（こちらは警告も出ない）
- **種類は中身で決める。** HTML や SVG は、名前が何であれテキストとして出す。サイトの画面と同じドメインで配るので、上げられたスクリプトを動かさないため
- **Cloudflare にはキャッシュさせない。** 消したファイルのリンクはすぐ切れる。ただし Discord や見た人のブラウザに残った分までは消せない
- 動画のサムネイルは作らない（ffmpeg を入れていないため）

## テスト

```bash
cargo test
cargo clippy --all-targets
```

## ライセンス

Copyright 2026 HRSM

[Apache License 2.0](LICENSE)
