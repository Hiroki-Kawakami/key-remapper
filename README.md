# key-remapper

macOS / Windows 用の最小構成キーリマッパー。

- macOS: キーボードを IOKit で占有し、変換したキーを [Karabiner-DriverKit-VirtualHIDDevice](https://github.com/pqrs-org/Karabiner-DriverKit-VirtualHIDDevice) の仮想キーボードから送る。デバイス別の指定ができる
- Windows: `WH_KEYBOARD_LL` フック + `SendInput`。デバイス別の指定はできない

```
key-remapper <config.toml>
```

## 設定ファイル

使えるキー名は `src/macos/keys.rs` と `src/windows/keys.rs` を参照。

### macOS

```toml
keyboard_type = "ansi"

[[remap]]
from = "caps_lock"
to = "left_control"

[[device]]
vendor_id = 0x0000
product_id = 0x0000
remap = [
  { from = "left_command", to = "left_option" },
  { from = "left_option", to = "left_command" },
]

[[tap]]
key = "left_command"
alone = "japanese_eisuu"
timeout_ms = 1000
```

- `keyboard_type` は仮想キーボードの配列。`ansi` / `iso` / `jis` のいずれかで、省略時は `ansi`。すべてのキーボードの入力がこの配列として扱われる
- `remap` は全キーボードに、`device` の `remap` は一致するキーボードにだけ適用する。両方に同じ `from` があれば `device` 側が優先
- `remap` の後に、F1〜F12 と fn の組み合わせを、入力元のキーボードが持つ割り当てで変換する。「F1、F2などのキーを標準のファンクションキーとして使用」の設定にも従う
- `tap` は最後に、すべてのキーボードをまとめて適用する
- `timeout_ms` は省略時 1000。押してから離すまでがこれ以上なら単独押しとみなさない。他のキーやマウスボタンを押した場合も取り消す

### Windows

```toml
[[remap]]
from = "caps_lock"
to = "left_control"

[[tap]]
key = "left_alt"
hold = "left_control"
alone = "japanese_eisuu"
```

- `remap` の後に `tap` が適用される
- `remap` に `final = true` を指定すると、置き換え後のキーは `tap` で変換されない（`tap` の単独押し判定の取り消しには使われる）。例えば `application` を `final = true` で `right_alt` にすると、`right_alt` に `tap` を設定していても、そのキーは素の右 Alt として送られる（`final` は Windows のみ。macOS ではエラーにする）
- `hold` を指定すると、`key` を押している間は `key` の代わりに `hold` を送る。上の例では物理 Alt が Ctrl として働き、単独で押したときだけ `alone` を送る。本物の Ctrl には影響しない（`hold` は Windows のみ。macOS ではエラーにする）
- `japanese_eisuu` / `japanese_kana` は `VK_IME_OFF` / `VK_IME_ON` を送る

## macOS

```sh
nix build
```

`result/Applications/KeyRemapper.app` ができる。次の構成で動かす。

- Karabiner-DriverKit-VirtualHIDDevice 9.1.0（client protocol 7）のドライバを有効にし、付属の `Karabiner-VirtualHIDDevice-Daemon` を LaunchDaemon で常駐させる
- `KeyRemapper.app` を固定のパスにコピーし、`codesign --force --sign -` で署名し直す
- `KeyRemapper.app/Contents/MacOS/key-remapper <config.toml>` を、`KeepAlive` を有効にした LaunchDaemon（root）で常駐させる
- `KeyRemapper.app/Contents/MacOS/key-remapper --request-access` を LaunchAgent（ログインユーザー）で起動する

### 入力監視の許可

必要な権限は「入力監視」だけ。`--request-access` は、許可がなければ「入力監視」の一覧に登録して設定画面を開く。スイッチをオンにすると、常駐しているプロセスが数秒以内に動き始める。

adhoc 署名では、バイナリが変わると許可が無効になる。次のコマンドで古い許可を消してから `--request-access` を実行し、スイッチをオンにし直す。

```sh
tccutil reset ListenEvent io.github.hiroki-kawakami.key-remapper
```

### 異常時の動作

仮想キーボードとの接続が切れたとき、またはメインスレッドが5秒以上止まったときは、プロセスを終了してキーボードの占有を解く。`KeepAlive` で起動し直すまでの間、キーボードは変換なしで使える。

## Windows

```sh
cargo build --release
```

`key-remapper.exe <config.toml>` で起動するとタスクトレイに常駐する。設定エラーはダイアログで表示する。管理者権限のウィンドウにも効かせる場合は、タスクスケジューラで「ログオン時」「最上位の特権で実行する」として登録する。
