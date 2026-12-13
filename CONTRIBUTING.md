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

依存クレートの第三者ライセンス一覧 `THIRD_PARTY_LICENSES.txt` は、[cargo-about](https://github.com/EmbarkStudios/cargo-about) で作ります（ビルド依存と開発依存は含めません）。手で直さないでください。

依存（`Cargo.toml` / `Cargo.lock`）や、設定の `about.toml`、テンプレートの `about.hbs`、cargo-about の版を変えても、作り直してコミットする必要はありません。CI（`.github/workflows/update-generated.yml`）が `main`・`develop` への push のたびに作り直し、変わっていれば一時ブランチから PR を作って、自動でマージします。

- 作業ブランチにはコミットしません（`main`・`develop` に入った後で直ります）。
- `main` にマージした後は、CI が Backport を起動して `develop` に戻します。
- Backport の自動マージなど、`GITHUB_TOKEN` によるマージではワークフローが起動しないため、そのブランチの一覧は次の push まで古いことがあります。

loudnorm 自身のライセンス `LICENSE` の著作権の年（`Copyright (c) <年> <名前>` の行）も、同じ CI が JST の今年に直します。範囲にはせず、1 つの年にします。年は手で直さないでください（`Copyright (c) <年> ` の行が 1 つでないと CI は失敗します）。

配布ファイルの `licenses/` に入る `THIRD_PARTY_LICENSES.txt` は、コミット済みのものではなく、`.github/workflows/build.yml` の `licenses` ジョブがビルドのたびに作ったものです（同じ cargo-about と同じ引数）。依存や `about.toml`・`about.hbs` を変えた変更では、そのビルドが作る一覧も変わります。

cargo-about は、CI と同じ版 0.9.3 を使います。版を上げるときは、`.github/actions/install-cargo-about/action.yml` の版と sha256、下の `cargo install` のコマンドの版も直してください。sha256 は、配布ファイル `cargo-about-<版>-x86_64-unknown-linux-musl.tar.gz` のものです。

手元で作り直して確かめたいときは、次のようにします。

```
cargo install cargo-about --version 0.9.3 --locked --features cli
```

`--features cli` が無いと、コマンドが入りません。

リポジトリのルートで、次のコマンドを実行します。

```
cargo about generate --locked --fail -o THIRD_PARTY_LICENSES.txt about.hbs
```

`about.toml` の `accepted` にないライセンスの依存が入ると、CI の作り直しも手元の作り直しも失敗します。そのライセンスを確かめて、許せるなら `accepted` に足してください。

- ライセンスを特定できない依存でも失敗します。その依存のライセンスを確かめて、`about.toml` の `clarify` で補ってください。
- `accepted` の順は、複数のライセンスから選べる依存（OR）でどれを選ぶかの優先順です。足すときは末尾に置いてください。
