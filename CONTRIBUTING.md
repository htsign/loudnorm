# loudnorm の開発

## ビルド（Windows）

```
cargo build --release
```

`target\release\loudnorm.exe` ができます。MSVC ツールチェーン（Visual Studio Build Tools）が必要です。

## コマンドライン（テスト用）

```
loudnorm --cli <フォルダ> [--method reencode|lossless|tags] [--tol 1.0] [--mp3 cbr320|cbr256|v0] [--out 出力フォルダ] [--jobs N] [--sample-peak] [--fallback] [--apply]
```

`--apply` を付けない限りファイルは変更しません。Windows では GUI アプリとしてビルドされるため起動時にコンソールは開きません。`--cli` のときは起動元のコマンドプロンプトに出力しますが、プロンプトは処理の終了を待たずに戻ります（`start /wait loudnorm.exe --cli ...` で待てます）。

## 第三者ライセンス一覧

依存クレートの第三者ライセンス一覧 `THIRD_PARTY_LICENSES.txt` は、[cargo-about](https://github.com/EmbarkStudios/cargo-about) で作ります（ビルド依存と開発依存は含めません）。依存（`Cargo.toml` / `Cargo.lock`）や、設定の `about.toml`、テンプレートの `about.hbs`、cargo-about の版を変えたら、作り直してコミットしてください。手で直さないでください。

cargo-about は版 0.9.3 を入れます（`--features cli` が無いとコマンドが入りません）。

```
cargo install cargo-about --version 0.9.3 --locked --features cli
```

リポジトリのルートで、次のコマンドを実行します。

```
cargo about generate --locked --fail -o THIRD_PARTY_LICENSES.txt about.hbs
```

`about.toml` の `accepted` にないライセンスの依存が入ると失敗します。そのライセンスを確かめて、許せるなら `accepted` に足してください。

- ライセンスを特定できない依存でも失敗します。その依存のライセンスを確かめて、`about.toml` の `clarify` で補ってください。
- `accepted` の順は、複数のライセンスから選べる依存（OR）でどれを選ぶかの優先順です。足すときは末尾に置いてください。
