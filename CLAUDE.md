# loudnorm 開発ガイド

フォルダ（サブフォルダ含む）内の楽曲のラウドネス（EBU R128）を測り、目標から外れた曲だけを補正する Rust + egui 製の GUI ツール。主な利用環境は Windows。UI の文言は日本語。

## 構成

| ファイル | 役割 |
|---|---|
| `src/main.rs` | 起動、ウィンドウ設定、`--cli`（テスト・スクリプト用） |
| `src/app.rs` | egui の画面（メニューバー、環境設定・バージョン情報のダイアログ、設定欄、グラフ、一覧、確認ダイアログ） |
| `src/core.rs` | 走査、ラウドネス解析（symphonia + ebur128、失敗時 ffmpeg）、統計と補正計画 |
| `src/apply.rs` | 補正の適用（ffmpeg で再エンコード、タグの引き継ぎ、バックアップ） |
| `src/lossless.rs` | 無劣化の補正（MP3 global_gain、Opus ヘッダゲイン）と MP3 のタグ位置の判定 |
| `src/ffmpeg.rs` | ffmpeg / ffprobe の検出と実行 |
| `src/settings.rs` | 設定ファイル（INI）の読み書き |
| `src/update.rs` | 更新の確認（GitHub Releases の最新版の取得と版の比較）と、配布ファイルの名前・URL・SHA-256 の特定とダウンロード |
| `src/self_update.rs` | 自己更新（置き換える対象の特定、SHA-256 の照合、アプリの取り出し、差し替え、退避した旧版の片付け） |
| `build.rs` | ビルド対象の target triple を `LOUDNORM_TARGET` として渡す（自己更新が配布ファイルを選ぶため）。Windows で exe にアイコン（`assets/icon.ico`）を埋め込む |
| `assets/` | アイコン（SVG 原画、.ico / .icns / .png） |
| `tools/make_icons/` | アイコンを SVG から作り直す Rust 製ツール（resvg）。本体のビルドには含まれず、独自の `Cargo.toml` / `Cargo.lock` を持つ |
| `packaging/` | 配布物の素材（Linux の `.desktop` と AppImage を作る `make-appimage.sh`、macOS の `Info.plist` の雛形） |
| `vendor/sctk-adwaita/` | sctk-adwaita 0.10.1 の公開版から、`src/title/ab_glyph_renderer.rs` の予備のフォント（Cantarell）の埋め込みだけを外したフォーク（`Cargo.toml` の `[patch.crates-io]` で差す） |
| `about.toml` | 第三者ライセンス一覧を作る cargo-about の設定（許可するライセンス、ビルド依存と開発依存の除外） |
| `about.hbs` | 第三者ライセンス一覧のテキストを出す Handlebars テンプレート（loudnorm 自身は一覧に載せない。版を上げても一覧が変わらないようにするため） |
| `THIRD_PARTY_LICENSES.txt` | 依存クレートの第三者ライセンス一覧（cargo-about の生成物。CI が作り直してコミットする。手で直さない） |
| `LICENSE` | loudnorm 自身のライセンス（MIT。著作権の年は CI の `update-generated.yml` が JST の今年に更新する。年は手で直さない） |

## バージョンとリリース

- ブランチは `main`（リリース済みの状態）と `develop`（次のリリースの統合先）の 2 本。
  - 通常の作業は `develop` から切ったブランチで行い、プルリクエストは `develop` に向ける。
  - リリースは `develop` → `main` のプルリクエストで行い、「Create a merge commit」でマージする（squash / rebase にすると `develop` 側のプルリクエストがリリースノートに載らず、`develop` と `main` の履歴もずれる）。このプルリクエストには `release` ラベルを付ける（`.github/release.yml` でリリースノートから除外される）。
  - リリース済みの版の緊急修正だけは `main` から切ったブランチで行い、`main` に向けて出す。
    - 緊急修正で上げるのは版のパッチ（3 桁目）だけにする。
      - マイナー・メジャーを上げると、下記の `develop` に戻すワークフローが失敗する。
      - CI やドキュメントだけの変更では上げない（`about.toml`・`about.hbs` の変更は CI・ドキュメントの変更に含めない。下記）。
  - `main` に push されると、`backport.yml` が `main` を `develop` にマージして戻すプルリクエストを出す。
    - 手で戻すのは、ワークフローが人に任せたときか、失敗したときだけにする。
    - `develop` の版はワークフローが決め、`Cargo.toml` と `Cargo.lock` の両方を直す。
      - `develop` の版が、まだ `develop` に戻していない緊急修正のうち最初のものを出す前の `main` の版（`main` と `develop` の merge-base の版）から上がっていれば、`develop` の版のパッチに、その版から `main` で上がったパッチの数（緊急修正の数）を足す。
        - 例: `main` 0.5.0、`develop` 0.5.2 のとき、`main` に緊急修正 0.5.1 を出して戻すと、`develop` は 0.5.3 になる。
        - 例: `main` 0.5.0、`develop` 0.5.1 のとき、`main` に緊急修正 0.5.1 を出して戻すと、版が同じでも `develop` は 0.5.2 になる。
      - 上がっていなければ、`main` の版をそのまま採る。
      - CI やドキュメントだけの変更（CI が作る `THIRD_PARTY_LICENSES.txt` と `LICENSE` の年だけのコミットを含む）は版を上げないため、緊急修正の数に入らない（`about.toml`・`about.hbs` の変更は CI・ドキュメントの変更に含めないため、パッチを上げて数に入る）。
    - `main` と `develop` の merge-base から `main` に差分が無ければ（リリース直後など）、何もしない。
    - 版の行以外が衝突しなければ、`develop` から切ったブランチ（`backport/main-<main の 12 桁>-develop-<develop の 12 桁>`）に `main` をマージし、版を直して検査し、`build.yml` でビルド・テストしてから、マージコミットで自動でマージする。
      - `GITHUB_TOKEN` で作ったプルリクエストでは `ci.yml` が承認待ちになり自動では走らないため、ワークフローの中で版の検査とビルド・テストをする。
      - マージした後、置き換わった古いバックポートのプルリクエスト（今の `main` に含まれる `main` のコミットから作ったもの）を閉じる。
      - この自動マージは `GITHUB_TOKEN` によるため push のワークフローが起動せず、マージ後の `THIRD_PARTY_LICENSES.txt` と `LICENSE` の年は `develop` への次の push まで古いことがある（`update-generated.yml` がその push で作り直す）。
      - ビルドの間に `develop` が進んだときは、マージせずに失敗する。
        - Actions で Backport を `main` で手動実行（workflow_dispatch）し直す。
    - 次のときは、`main` を指すブランチ `backport/main-<main の 12 桁>` から `develop` へのプルリクエストを開いたまま残し、人に任せる（ワークフローは成功で終わる）。
      - 版の行（`Cargo.toml` / `Cargo.lock`）以外が衝突したとき。
      - `.github/workflows` を変える push が `GITHUB_TOKEN` で拒否されたとき。
      - 自動でマージするためのブランチが、別の中身ですでにあるとき。
    - 人に任せられたら、そのブランチに `develop` をマージして衝突を解き、ワークフローのジョブサマリーに出る版を `Cargo.toml` と `Cargo.lock` に設定して push する。
      - サマリーに版を計算できなかった旨が出たときは、版を上の規則で求める。
      - マージする直前に `develop` の版を確かめ、版を設定した後に進んでいれば、`develop` をマージし直して版を上の規則で求め直す。
      - `THIRD_PARTY_LICENSES.txt` や `LICENSE` の年が衝突したら、どちらを採ってもよい（CI が `develop` への次の push で作り直す）。
      - `main` 自体には入れない。
      - このプルリクエストも「Create a merge commit」でマージする（squash / rebase にすると緊急修正が `develop` の履歴に入らず、次のリリースで同じ箇所が衝突するため）。
    - ワークフローが失敗したとき（ビルド・テストの失敗、`main` と `develop` の merge-base が複数あるときなど）は、ジョブのログで原因を確かめる。
      - 原因は `develop` か `main` で直し、バックポートのブランチには push しない。
      - 直してから Backport を `main` で手動実行し直すか、手で戻す。
        - 手で戻すときは、`main` を指すブランチを自分で作って `develop` をマージし、版を上の規則で求めて設定し、`develop` へのプルリクエストで出す（マージ直前の `develop` の版の確認と「Create a merge commit」でのマージは、人に任せられたときと同じ）。
    - ワークフローはブランチを force push しない（同名のブランチがすでにあれば、同じマージ結果なら使い回し、そうでなければ上書きしない）。
    - プルリクエストを作れるよう、リポジトリの Settings → Actions → General で「Allow GitHub Actions to create and approve pull requests」を有効にしておく。
  - `main`・`develop` には、`update-generated.yml`（下記）が `THIRD_PARTY_LICENSES.txt` と `LICENSE` の著作権の年を直すプルリクエストを出して、マージすることがある。
    - このコミットは `THIRD_PARTY_LICENSES.txt` と `LICENSE` の年だけを変えるので、版は上げない。
    - マージが `GITHUB_TOKEN` によるため、push で起動する `release.yml`・`backport.yml` は動かない。
    - `main` にマージした後は、ワークフローが Backport を起動して `develop` に戻す。
    - このマージで `develop` → `main` のプルリクエストの head が進んでも、`ci.yml` は走り直さない。
    - このプルリクエストのように `THIRD_PARTY_LICENSES.txt` と `LICENSE` だけを変えるプルリクエストでは、`ci.yml` を起動しない（`paths-ignore`。`GITHUB_TOKEN` で開いたプルリクエストの実行は承認待ちのまま期限切れになり、失敗として残るため）。
- 変更のたびに `Cargo.toml` の `version` を上げ、`Cargo.lock` も更新する（CI は `--locked` でビルドする）。
  - バグ修正などの軽微な変更: パッチ（3 桁目）
    - UI の配置や操作の調整（スクロールバーの位置、ペインのリサイズなど）もパッチ。
  - 機能追加: マイナー（2 桁目。3 桁目は 0 に戻す）
    - UI では、ペインの構成が変わる、ペインが増えるなどの大きめの変更（画面全体の作り直しのような根本的な変更には至らないもの）もマイナー。
  - UI の根本的な変更、計算アルゴリズムの一新などの大きな変更: メジャー（1 桁目）
  - `develop` に入れるプルリクエストごとに、その変更の種類に応じて `develop` の版から上げる。
    - `develop` の版がすでに `main` より上がっていても重ねて上げる。次のリリースに入る変更をまとめて 1 回だけ上げることはしない。
    - 例: `main` が 0.4.0 のとき、アイコンの調整 → 0.4.1、配布形式の変更 → 0.4.2、自己更新の追加 → 0.5.0。リリースは 0.5.0 だが、0.4.x を経た上でのマイナー更新として扱う。
    - 理由: 版の数字から変更の数が分かるようにするため（0.5.2 なら、0.5.0 の後に修正が 2 件あったと分かる）。
  - CI やドキュメントだけの変更では上げなくてよい（`about.toml`・`about.hbs` の変更は配布物に入る一覧を変えるため含めず、パッチを上げる）。
  - CI はプルリクエストのマージ結果の版を向き先のブランチの版と比べ、同じなら警告、下がっていればエラーにする。`develop` → `main` で同じならエラーにする。
  - プルリクエストでは、CI が `.github/scripts` の unittest も実行する。
- `main` に push され、その版のリリースがまだなければ `release.yml` が全プラットフォームをビルドして `v<version>` を Releases に登録する。`develop` → `main` のプルリクエストでは、マージ時に出るリリースノートの下書きを CI のジョブサマリーに出す。
- 配布対象は最低限 Windows x64 と Linux x64。加えて Windows ARM64、Linux ARM64、macOS（Intel / Apple シリコン）も出す。Linux は cargo-zigbuild で glibc 2.17 を下限にリンクし、ランナーの Ubuntu の版に依存させない（CI で必要な glibc の版を検査する）。
- 配布形式は OS ごとに決まっていて、ファイル名は `loudnorm-v<version>-<target>.<拡張子>`、README の隣に `licenses/`（`LICENSE` と、`build.yml` が梱包時に生成した `THIRD_PARTY_LICENSES.txt`。コミット済みの一覧は使わない）を置く。
  - Windows: exe・README・`licenses/` の zip。
  - macOS: `loudnorm.app`（`packaging/macos/Info.plist` の雛形に版と最低 OS 版を埋め、`assets/icon.icns` を入れる）と README と `licenses/` を `ditto` で zip にしたもの。Developer ID の署名・公証はしない（ad-hoc 署名のみ）。
  - Linux: AppImage（`packaging/linux/make-appimage.sh`）を入れた tar.gz（zip だと展開ツールによっては実行権限が落ちるため）。AppDir は仕様どおり `AppRun`・`.desktop`・アイコン・`.DirIcon`（アイコンへのシンボリックリンク）を持つ。
    - 中身は `loudnorm-v<version>-<target>/` に `loudnorm.AppImage`、README、`licenses/`。
    - AppImage の名前に版を入れない（同じ場所で差し替えれば、`<AppImage>.config` が版をまたいで変わらないため）。
    - tar にビルド機の所有者情報は入れず、項目を名前順に並べる（`--owner=0 --group=0 --numeric-owner --sort=name`）。
    - appimagetool と AppImage のランタイムは版を固定し、ダウンロードの sha256 を `build.yml` のマトリクスに書いて検証する。上げるときは両方更新する。
    - ランタイムは静的リンクで、glibc の下限を上げず、libfuse2 も要らない。
- `main` 以外への push でも `ci.yml` が同じビルドとテストを全プラットフォームで実行する。ただし `src/`、`build.rs`、`assets/`、`packaging/`、`vendor/`、`Cargo.toml`、`Cargo.lock`、`about.toml`、`about.hbs`、`.gitattributes`、`.github/actions/`、`.github/workflows/build.yml` のどれも変わらない push（CI やドキュメントだけの変更など）では実行しない。
  - この条件は版を上げるかどうかを決めない（版は上の規則による）。
- プルリクエストは、変更内容を表す適切なタイトルだけを付け、本文は空のまま作成する。
  - ただし Issue を起点にするときは、本文に `closes #<Issue の番号>` の行だけを書く。
    - 複数の Issue を閉じるときは、Issue ごとに 1 行ずつ書く。
    - Issue の一部だけに対応するときは、先にその部分の sub-issue を立て、それを起点にする。
- Issue の解決に取り掛かるときは、起点にする Issue（複数ならそれぞれ。起点が sub-issue なら、その親の Issue も）のステータス（REST API の Issue の `status`）を In progress にする。
  - 変えられないときは、その旨をユーザーに伝えて作業を続ける。
    - ただし Claude Code の permissions の deny・フック・auto モードの判定に止められたときは、作業を中断してユーザーに報告する。
    - ほかの手段（ラベル、コメント、Projects のステータスなど）で代用しない。

## 実装方針

### 補正
- できるだけ多くのファイルに手を加えない。目標から許容幅（既定 ±1.0 dB）に収まる曲は変更しない。
- 目標は中央値（既定）、平均値、トリム平均、変更が最少になる値、カスタムから選ぶ。グラフのクリックや数値入力でカスタムにできる。
- 調整方法は既定が再エンコード。ほかに無劣化優先（MP3 global_gain 1.5 dB 単位、Opus ヘッダゲイン）と ReplayGain タグのみ。
- MP3 の再エンコードは LAME で CBR 256 kbps 以上か同等の VBR（V0）。FLAC / ALAC / WAV は元のビット深度のまま。
- 音量を上げるときは真のピークが上限（既定 −1.0 dBTP）を超えないよう抑える。
- 解析だけではファイルを変えない。適用は確認ダイアログを経てから。上書き時は元ファイルを `_loudnorm_backup` に同じ階層で移す。更新日時は既定で元のまま保つ。

### タグ
- 元ファイルのタグ（歌詞、ジャケット画像、独自フレームを含む）は必ず引き継ぐ。
  - MP3 は ID3v2 / APEv2 / ID3v1 をバイト単位でそのまま移す。
  - ほかの形式は lofty の具体型（FlacFile、Mp4File、VorbisFile、WavFile）で読み書きし、汎用 Tag 経由の変換で情報を落とさない。

### UI
- exe（`build.rs` が `assets/icon.ico` を Windows リソースとして埋め込む）とウィンドウ（`assets/icon-256.png`）には、同じ `assets/` のアイコンを使う。
  - 原画は `icon.svg`（棒 4 本）と `icon-small.svg`（棒 3 本。16 px でも棒を見分けられるよう減らした）。
  - SVG を直したら、リポジトリのルートで `cargo run --release --locked --manifest-path tools/make_icons/Cargo.toml` を実行し、`icon.ico`・`icon.icns`・`icon-256.png` を作り直す。
    - 描画は resvg（ブラウザや Node.js は要らない）。同じサイズと SVG の画像は 1 度だけ描いて共有する。同じ CPU アーキテクチャと同じ `Cargo.lock` なら同じバイト列になる（コミット済みの資産は x86_64 で作ったもの）。
    - 16・20・24・32 px は `icon-small.svg`、40・48・64・256 px と `icon-256.png` は `icon.svg` から作る（20・40・64 px は Windows の拡大表示用）。
    - `.ico` の各エントリは PNG で、256 px のエントリは `icon-256.png` と同一にする。
    - `.icns`（macOS の `.app` 用）は PNG のエントリ `ic07`〜`ic14`（32〜1024 px）を持ち、SVG の選び方は `.ico` と同じ。`ic08`・`ic13`（256 px）は `icon-256.png` と同一にする。
  - Windows のタイトルバー・タスクバー・Alt+Tab には eframe が `icon-256.png`（棒 4 本）を縮小して使い、エクスプローラーの 16 px には `.ico` の小サイズ（棒 3 本）が使われる（この差は許容する）。
  - Wayland ではウィンドウのアイコンを `with_icon` でなく、app_id（`loudnorm`）に一致する `.desktop` ファイルから決める。
    - 配布物に同梱する `loudnorm.desktop`（元は `packaging/linux/loudnorm.desktop`）には `StartupWMClass=loudnorm` を書く。
- 画面（egui）のフォントは OS のものだけを使い、egui の既定フォントは実行ファイルに埋め込まない（eframe の `default_fonts` を外す。ライセンス表記の要るフォントを同梱しないため）。
  - 日本語 UI フォントを 1 つだけ選んで最優先にする（Yu Gothic UI → Meiryo UI → MS UI Gothic の順）。別の英字用フォントと混在させるとベースラインがずれる。
    - 決め打ちの場所（macOS のヒラギノ角ゴシック、Linux の Noto Sans CJK を含む）に見つからなければ、OS のフォールバックに「あ」を日本語（`ja`）で問い合わせたフォントを選ぶ（`egui_system_font_provider`）。
    - どちらも無ければ、フォントは設定せず eframe の `system_fonts` に任せる（最初に見つかったフォントが基準になり、先に描く文字で行の高さが変わりうる）。
  - 選んだフォントに無い文字（`⚠` `✔` など）は、eframe の `system_fonts` が OS から補う。
  - eframe の既定 feature のうち `default_fonts` 以外は明示して残す。
    - `winit/default` は外から指定できないため、同じ feature を得る `winit` を直接の依存に足している（Wayland でアプリ側が描くウィンドウ枠にタイトルを出す `wayland-csd-adwaita` のため。`libwayland` の動的な読み込みは、`clipboard` から有効になる）。
      - `wayland-csd-adwaita` の sctk-adwaita は、タイトル用の予備のフォント（Cantarell、OFL 1.1）を埋め込むため、`vendor/sctk-adwaita/` のフォークで外してある（これで実行ファイルはフォントを 1 つも埋め込まない）。
        - OS のフォントを `fc-match` で引けなければ、Wayland のアプリ側の枠にタイトルの文字は出ない（ボタンは出る）。
        - `vendor/sctk-adwaita/` には公開版の `Cargo.toml`・`src/`（フォントを除く）・`CHANGELOG.md`・`README.md`・`LICENSE`（MIT の条件で、著作権表示と許諾文を同梱するため）だけを置き、`src/title/ab_glyph_renderer.rs` 以外は公開版とバイト単位で同じに保つ（フォントが無いことは `cargo test` が検査する）。
      - eframe を上げるときは、eframe の `[features] default` と eframe が使う winit の版を確かめ、`Cargo.toml` の feature の一覧と `winit` の版を合わせる（版がずれると winit が 2 つ入り、`wayland-csd-adwaita` が効かなくなる）。
        - winit が使う sctk-adwaita の版が変わって `[patch]` が使われなくなる（Cantarell 入りの公開版が黙って戻る）と、`cargo test` が `Cargo.lock` の `[[patch.unused]]` と sctk-adwaita の取得元を検査して失敗するので、フォークを合わせるか、埋め込みの無い描画を選べるなら `[patch.crates-io]` ごと外す（そのとき `vendor/` と関連するテストも消す）。
- 一覧はフォルダとファイル名を別の列にし、長い名前は中間を省略する（`abc…xyz`）。ツールチップにはその列の省略前の値を出す。
- 設定欄が長くなっても適用ボタンは常に見える位置に置く。
- 画面の設定値（ffmpeg の場所、方法、許容幅、目標、ピーク上限、再エンコード設定、並列数、出力、更新日時の保持、ウィンドウサイズ、列幅、グラフの表示など）は `settings.ini` に保存し、次回起動時に読み込む。新しい設定を足すときも同様にする。
  - 場所は Windows が `%APPDATA%\loudnorm\settings.ini`、Linux / macOS が `$XDG_CONFIG_HOME/loudnorm/settings.ini`（未設定なら `~/.config/loudnorm/settings.ini`）。exe と同じフォルダに `settings.ini` があればそちらを優先する。
    - AppImage では隣の `settings.ini` は読まない（他のアプリと同じフォルダに置かれやすく、別のアプリの設定を上書きしうるため）。
      - 持ち運び用は AppImage 標準の `--appimage-portable-config`（`XDG_CONFIG_HOME` を `<AppImage>.config` に向ける）に任せる。
    - macOS では exe のフォルダ（`.app` の中）の `settings.ini` を見ない（署名済みのバンドルにファイルを足すと署名が壊れ、隔離されたまま起動したときは `.app` の隣も見えないため）。
- ffmpeg の場所は「設定」→「環境設定…」のダイアログで、フォルダ選択とファイル選択の両方で指定できるようにする。
  - ffmpeg の探索では、`APPDIR` の下で動いているときだけ、`APPIMAGE` の親フォルダを exe のフォルダとして扱う（`ffmpeg::exe_dir`）。
  - macOS では exe のフォルダを探さず、PATH の後に Homebrew の 2 か所（`/opt/homebrew/bin`、`/usr/local/bin`）を探す（Finder から起動した GUI アプリの PATH に Homebrew の場所は入らないため）。

### 処理
- 解析と適用は曲単位で並列に実行する。並列数の既定は論理コア数 − 1（最低 1）。
- GPU はオーディオのエンコード・デコードに使えない（NVENC / NVDEC は映像専用）。

### 更新
- 「ヘルプ」→「バージョン情報…」の「更新」で、動いているアプリ自身を新しいリリースに置き換える（Windows は exe、Linux は `$APPIMAGE` の AppImage、macOS は `.app` 全体）。
  - 旧版は同じフォルダの `.<名前>.old`（例: `.loudnorm.exe.old`）へ名前を変えて退避してから、新しい版を置く（Windows では動いている exe を消せないため）。
  - 退避した旧版は次の起動時に消す。
    - 消す処理が終わるまで「更新」は押せない（消せなかったときも、終わった後は押せる。残った旧版は次の更新で消し、消せなければ別の名前へ移す）。
  - Linux で AppImage から起動していないとき、Windows で exe が一時フォルダの下にあるとき（zip を展開せずに開いたとき）、macOS で `.app` の中から起動していないときや App Translocation の下（パスに `AppTranslocation` を含む）で動いているときは更新しない。
- 更新後に新しい版を起動するときは、起動方法を引き継ぐ。
  - Linux で AppImage を展開して動かしている（`APPDIR` の最後の名前が `appimage_extracted_` で始まる）ときだけ、`--appimage-extract-and-run` を付ける。
  - ランタイムはこの引数を取り除いてからアプリを起動するため、アプリは `APPDIR` で見分ける。
- ダウンロードするのは、この target の配布ファイル（`loudnorm-v<version>-<target>.{zip,tar.gz}`）と `SHA256SUMS.txt` だけにする。
  - URL は `https://github.com/htsign/loudnorm/releases/download/v<version>/<ファイル名>` と一致するものに限る。
  - 配布ファイルは `SHA256SUMS.txt` の SHA-256 と照合してから使う。
  - https だけを使い、サイズの上限（200 MiB）とタイムアウト（接続 30 秒、全体 30 分）を設ける。
- アーカイブからはアプリの項目（`loudnorm.exe`・`loudnorm.AppImage`・`loudnorm.app`）だけを取り出す。
  - その下にリンクや `..` などを含むパスがあれば、何も取り出さずに失敗させる。
- 設定は新しい版を起動する直前に最後の保存をし、起動できた後は保存しない（新しい版が保存した設定を古いプロセスが上書きしないため）。
- 解析中・適用中は更新できず、更新中はほかの操作も始められない。
- 起動時の更新の確認は「設定」→「環境設定…」で止められる（`settings.ini` の `[update]` `check_on_startup`）。
  - 手動の確認と更新は、この設定にかかわらず通信する。
- 更新の確認と自己更新の通信では、プロキシは環境変数（`HTTPS_PROXY` など）からだけ読み、TLS のルート証明書は同梱の webpki-roots を使う（OS の証明書ストアは使わない）。

### Windows
- 起動時にコンソールを開かない（`windows_subsystem = "windows"`）。`--cli` のときだけ親プロセスのコンソールに接続する。
- 子プロセス（ffmpeg）は `CREATE_NO_WINDOW` で起動する。
- deprecated な API は使わない（例: filetime ではなく std の `File::set_times`）。

## 確認

- `cargo test` で統計・設定まわりのユニットテストと、アイコン資産（`.ico` と `.icns` の各サイズ、256 px のエントリと `icon-256.png` の一致）の検査と、`vendor/` にフォントが無いことと sctk-adwaita の取得元の検査を実行する（`vendor/sctk-adwaita` のテスト（OS のフォントを引けない・読めないときに panic しない）はルートの `cargo test` では走らないので、`cargo test --package sctk-adwaita` で別に実行する。`build.yml` は Linux のジョブだけで実行する）。
- `python3 -m unittest discover -s .github/scripts -p 'test_*.py'` で、版の計算とバックポートのマージのスクリプト（`.github/scripts/`）をテストする。
- 依存（`Cargo.toml` / `Cargo.lock`）、`about.toml`・`about.hbs`、cargo-about の版を変えると、リポジトリの `THIRD_PARTY_LICENSES.txt` は古くなる（配布物の一覧は梱包時に `build.yml` が作るので古くならない）。
  - `update-generated.yml` が、`main`・`develop` への push ごと（と手動実行）に一覧を作り直して `LICENSE` の著作権の年を JST の今年（範囲にせず 1 つの年）にし、変わっていれば一時ブランチから PR を出して、マージコミットで自動でマージする。
    - 手で（エージェントも）作り直してコミットする必要はない（確かめたいときの手順は `CONTRIBUTING.md`）。
    - 作業ブランチにはコミットしない（コミットが PR の head になると、そこで CI が走らないため）。
      - 作業ブランチの一覧は、`main`・`develop` に入った後で直る。
    - 細かい挙動（ブランチが進んだときの見送り、一時ブランチの扱いなど）はワークフローのコメントに書いてある。
    - 一覧を作れなかったとき（`accepted` にないライセンスの依存が入ったときなど）や、`LICENSE` に `Copyright (c) <年> ` の行が 1 つでないときは失敗する。
      - 依存ならその依存を確かめて直し（下記）、`LICENSE` なら行を `Copyright (c) <年> <名前>` の形に直す。
  - cargo-about は `.github/actions/install-cargo-about` の composite action で入れる。
    - 版と、ダウンロードの sha256 は、この action の中の 1 か所に固定する（ワークフローには書かない）。
    - 上げるときは、この 2 つと `CONTRIBUTING.md` の版（本文と `cargo install` のコマンド）を一緒に直す。
  - `about.toml` の `accepted` に足すとき、ライセンスを特定できない依存を `clarify` で補うときは、先にユーザーに確認する（生成の失敗を消すために自分で足さない）。
  - `accepted` の順は、複数のライセンスから選べる依存（OR）でどれを選ぶかの優先順になる。足すときは末尾に置く。
- 補正の結果は `--cli <フォルダ> [--apply]` で確かめられる（ラウドネス、タグ、サンプル数の比較）。
- Windows 固有のコード（フォント、ダイアログ、コンソール、exe へのアイコン埋め込み、タイトルバー・タスクバーのアイコン）は Linux では確認できないため、その旨を明記する。
- macOS の `.app` の組み立て（`otool`・`plutil`・`ditto`）は Linux では確認できず、CI で確かめる。x86_64 の AppImage は Linux で `make-appimage.sh` を実行して確かめられる（環境変数 `APPIMAGE_ARCH=x86_64` と、`build.yml` で固定している版の appimagetool・ランタイムが要る）。
