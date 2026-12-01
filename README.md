# loudnorm — フォルダ一括の音量そろえ

フォルダ（サブフォルダ以下すべて）の曲のラウドネス（EBU R128 / ITU-R BS.1770 の積分ラウドネス）を測り、
**目標から許容幅を超えてずれた曲だけ** を補正します。許容幅に収まる曲には一切手を加えません。

目標は次から選べます。上部のグラフをクリックするか数値を入力すると「カスタム」になります。

| 目標 | 内容 |
|---|---|
| 中央値（既定） | 外れ値に強い代表値 |
| 平均値 | LUFS の算術平均 |
| トリム平均 | 小さい側・大きい側それぞれ 10% を除いた平均 |
| 変更が最少になる値 | 許容幅に収まる曲が最も多くなる値（同数なら中央値に近いもの） |
| カスタム | 任意の値 |

グラフは「分布（各曲）」と「分布曲線」（カーネル密度推定）を切り替えられ、下に箱ひげ（Q1・中央値・Q3、◆は平均）を表示します。
分布曲線は各曲の LUFS のカーネル密度推定（ガウス核、Silverman の目安でバンド幅を決定）で、高さは最も密な所を 1 とした相対値です。目標から許容幅の外は橙、内は灰で塗り、許容幅の境界を青の縦線で示します（ReplayGain タグのみでは全体を灰で表示）。

対応形式: MP3 / FLAC / M4A（AAC・ALAC）/ Ogg Vorbis / Opus / WAV

## インストールと起動

GitHub Releases の配布ファイルから、お使いの OS と CPU に合うものをダウンロードします（ファイル名は下の「バージョンとリリース」の表）。インストーラーはありません。

### Windows

zip を展開し、`loudnorm.exe` を実行します。フォルダごと好きな場所に置けます。

### macOS

zip を展開すると `loudnorm.app` が入っています。「アプリケーション」などへ置いて開きます。Intel Mac は `x86_64-apple-darwin`、Apple シリコンは `aarch64-apple-darwin` です。

Developer ID での署名と公証はしていない（ad-hoc 署名のみ）ため、初回は macOS が開くのをブロックします。次のどちらかで開けます。

- 一度開こうとしたあと、「システム設定」→「プライバシーとセキュリティ」を下へスクロールし、「このまま開く」を押して確認する
- ターミナルで隔離属性を外す: `xattr -dr com.apple.quarantine /Applications/loudnorm.app`（パスはアプリを置いた場所に合わせる）

### Linux

tar.gz を展開すると、フォルダ `loudnorm-v<version>-<target>/` が作られ、中に AppImage（`loudnorm.AppImage`）と README が入っています。AppImage には実行権限が付いているので、そのまま起動できます。

```
tar --extract --file loudnorm-v<version>-x86_64-unknown-linux-gnu.tar.gz
cd loudnorm-v<version>-x86_64-unknown-linux-gnu
./loudnorm.AppImage
```

- glibc 2.17 以降が必要です。
- AppImage は FUSE（`fusermount`（または `fusermount3`）とカーネルの fuse モジュール）で自分自身をマウントして動きます。多くのディストリビューションに入っています。
  - この AppImage のランタイムは静的リンクなので、`libfuse2` は要りません。
- FUSE が使えない環境では、展開して動かせます。
  - `./loudnorm.AppImage --appimage-extract-and-run`（環境変数 `APPIMAGE_EXTRACT_AND_RUN=1` でも可）
  - または `./loudnorm.AppImage --appimage-extract` で `squashfs-root/` に展開し、`squashfs-root/AppRun` を実行
    - この場合、ffmpeg は `squashfs-root/usr/bin/` を「exe と同じフォルダ」として探します。
- X11 / Wayland / OpenGL などのライブラリは同梱せず、システムのものを使います。
- ランチャーやファイルマネージャーのアイコン、Wayland でのウィンドウアイコンは `.desktop` から決まります。AppImage は `.desktop` を持っていますが、メニューへ登録するには AppImageLauncher や appimaged などのデスクトップ統合ツールを使ってください。

## ビルド（Windows）

```
cargo build --release
```

`target\release\loudnorm.exe` ができます。MSVC ツールチェーン（Visual Studio Build Tools）が必要です。

## 実行に必要なもの

- **ffmpeg と ffprobe**（再エンコードと、Opus など一部形式の解析に使用）
  - PATH 上、exe と同じフォルダ（AppImage では AppImage のあるフォルダ）、または「設定」→「環境設定…」で指定した場所から探します。
    - exe と同じフォルダを探すのは Windows と Linux です。
    - macOS では、PATH の後に Homebrew の場所（`/opt/homebrew/bin`、`/usr/local/bin`）も探します。
  - MP3 の再エンコードには libmp3lame、Vorbis には libvorbis を含むビルドが必要です（起動時に検出し、ない場合はその形式だけ失敗します）。
- 解析は MP3・FLAC・AAC-LC・ALAC・Vorbis・WAV なら ffmpeg なしでも動きます（Opus と HE-AAC は ffmpeg が必要）。ffmpeg なしで適用できるのは「無劣化を優先」の MP3 と「ReplayGain タグだけ」です。

## 使い方

1. 「選択…」（または「ファイル」→「フォルダを開く…」）でフォルダを選ぶ（Windows と Linux では、実行ファイルにフォルダをドロップして起動しても可）。自動で解析します。
2. 中央値・分布・各曲の補正量を確認する。**この時点ではファイルは変更されません。**
3. 方法・許容幅・出力先を決めて「N 曲に適用…」→「実行」。
4. 結果を確かめるときは再解析してください（適用後は二重適用を防ぐため、再解析するまで適用できません）。

## 速度

解析も適用も曲単位で並列に処理します（既定は CPU の論理コア数 − 1、画面の「同時に処理する曲数」で変更可）。
「真のピークを測る」をオフにするとサンプルピークで代用し、解析が速くなります（ピーク制限の判定は甘くなります）。

## 設定ファイル

画面の設定（ffmpeg の場所、方法、許容幅、ピーク上限、再エンコード設定、並列数、真のピーク、出力、更新日時の保持、起動時の更新確認、最後に解析したフォルダ、ウィンドウの大きさと最大化、グラフの表示、一覧の列幅）は、変更するたびに INI ファイルへ保存され、次回起動時に読み込まれます。

- 既定の場所:
  - Windows: `%APPDATA%\loudnorm\settings.ini`
  - Linux / macOS: `$XDG_CONFIG_HOME/loudnorm/settings.ini`（`XDG_CONFIG_HOME` が未設定なら `~/.config/loudnorm/settings.ini`）
- 持ち運び用（ポータブル化）:
  - Windows の場合は、`loudnorm.exe` と同じフォルダに `settings.ini` を置くとポータブル化できます。
  - Linux の場合は、`loudnorm.AppImage` を一度 `--appimage-portable-config` を付けて実行するとポータブル化できます。
- 手で編集しても構いません。読めない値は既定値に戻し、ログに表示します。

## 更新

### 更新の確認

起動時に GitHub（`api.github.com`）へ最新のリリースを問い合わせ、新しいバージョンがあればメニューバーの右端に「新しいバージョン vX.Y.Z があります」と表示します。クリックすると「バージョン情報」が開き、現在のバージョンと最新のバージョン、リリースページへのリンクを確認できます。

- 起動時の確認は既定でオンです。「設定」→「環境設定…」の「起動時に更新を確認する」で切り替えられます（設定ファイルでは `[update]` の `check_on_startup`）。
  - オフのときは起動時には通信しません（下の「更新を確認」と「更新」を押したときは通信します）。
- 「ヘルプ」→「バージョン情報…」の「更新を確認」で、いつでも手動で確認できます。
- 確認のリクエストには、アプリ名とバージョン（User-Agent）が含まれます。確認できなかったとき（オフライン等）も、ほかの操作には影響しません。

### 新しいバージョンへの更新

新しいバージョンがあるときは、「バージョン情報」の「更新」を押すと、お使いの OS と CPU 向けの配布ファイルと `SHA256SUMS.txt` を GitHub からダウンロードし、SHA-256 が一致することを確かめてから今のアプリを置き換えます。置き換えが終わると新しいバージョンが起動し、今のアプリは閉じます。設定は新しいバージョンを起動する前に保存され、そのまま引き継がれます。

| OS | 置き換えるもの |
|---|---|
| Windows | 起動している `loudnorm.exe` |
| macOS | `loudnorm.app`（中身ごと） |
| Linux | 起動している AppImage（`loudnorm.AppImage`） |

- 解析中・適用中は押せません。
- 古いバージョンは同じフォルダに `.<名前>.old`（例: `.loudnorm.exe.old`）として退避し、次の起動時に消します。
- アプリのあるフォルダに書き込めないと更新できません（Windows の `Program Files` など）。
  - 書き込める場所に置いてください。
- Windows では、zip を展開せずに開いたまま `loudnorm.exe` を起動していると更新できません。
  - zip を展開し、展開したフォルダから起動してください。
- Linux では、AppImage から起動していないとき（`squashfs-root/AppRun` を直接実行したときなど）は更新できません。

### 通信

更新の確認と更新では GitHub に接続します。通信は HTTPS だけで、プロキシは環境変数（`HTTPS_PROXY` など）で指定したものだけを使います（OS のプロキシ設定は読みません）。

## 調整方法

| 方法 | 内容 | タグ |
|---|---|---|
| 再エンコード（既定） | ずれた曲を 0.01 dB 精度で補正して再エンコード。MP3 は LAME（CBR 320 / 256 / VBR V0 から選択）、FLAC・ALAC・WAV は元のビット深度のまま可逆、AAC は元のビットレート以上、Vorbis は品質指定 | 元ファイルから引き継ぐ |
| 無劣化を優先 | MP3 はフレームの global_gain を 1.5 dB 単位で書き換え（mp3gain と同じ方式、再エンコードなし）。FLAC / WAV は可逆なので再エンコード。AAC / Vorbis はスキップ（オプションで再エンコード） | MP3 はバイト単位で無変更 |
| ReplayGain タグだけ | 音声は変えず、全曲に ReplayGain 2.0（基準 −18 LUFS）の track gain / peak を書き込む | 追加のみ |

Opus はどの方法でも、ヘッダの出力ゲイン（Q7.8、1/256 dB 単位）を書き換えます。再エンコードはしません。

### タグの引き継ぎ

- **MP3**: 元ファイル先頭の ID3v2 ブロックと末尾の APEv2 / ID3v1 を **バイト単位でそのまま** 新しい音声の前後に付けます。歌詞（USLT / SYLT）、ジャケット（APIC）、独自フレームも含めて変わりません。
- **FLAC / Ogg Vorbis / M4A / WAV**: lofty で元ファイルのタグ（Vorbis comment と PICTURE、MP4 の ilst と covr、RIFF INFO と ID3 チャンク）を読み、新しいファイルへ書き込みます。

### 安全策

- 上書き時は元ファイルを `対象フォルダ\_loudnorm_backup\` に同じ階層で移します（このフォルダは走査対象外）。
- 「変更した曲だけ別フォルダへ」を選ぶと元ファイルには触れません。
- 上げる方向の補正は、既定で真のピークが −1.0 dBTP を超えないよう抑えます。
- 更新日時は既定で元のまま保ちます。
- 既存の ReplayGain タグがある曲を補正すると、そのタグの値は補正前のままになります（表に注記が出ます）。

## コマンドライン（テスト用）

```
loudnorm --cli <フォルダ> [--method reencode|lossless|tags] [--tol 1.0] [--mp3 cbr320|cbr256|v0] [--out 出力フォルダ] [--jobs N] [--sample-peak] [--fallback] [--apply]
```

`--apply` を付けない限りファイルは変更しません。Windows では GUI アプリとしてビルドされるため起動時にコンソールは開きません。`--cli` のときは起動元のコマンドプロンプトに出力しますが、プロンプトは処理の終了を待たずに戻ります（`start /wait loudnorm.exe --cli ...` で待てます）。

## バージョンとリリース

開発は `develop` ブランチに集め、`develop` を `main` にマージしたときにまとめてリリースします。`main` は常にリリース済みの状態です。

バージョンは `Cargo.toml` の `version` で管理し、`develop` に入れるプルリクエストごとに、変更の種類に応じて次の基準で上げます（`Cargo.lock` も一緒に更新）。`develop` の版がすでにリリース（`main`）より上がっていても重ねて上げるため、1 回のリリースの間に何度か上がることがあります。

| 変更 | 上げる桁 | 例 |
|---|---|---|
| バグ修正などの軽微な変更 | パッチ（3 桁目） | 0.2.0 → 0.2.1 |
| 機能追加 | マイナー（2 桁目） | 0.2.1 → 0.3.0 |
| UI の根本的な変更、計算アルゴリズムの一新などの大きな変更 | メジャー（1 桁目） | 0.3.0 → 1.0.0 |

`main` に push されたとき、その版のリリースがまだなければ GitHub Actions が全プラットフォーム向けにビルドし、Releases に `v<version>` として登録します（タグもそのコミットに作成）。

| 配布ファイル | 対象 |
|---|---|
| `loudnorm-v<version>-x86_64-pc-windows-msvc.zip` | Windows x64 |
| `loudnorm-v<version>-aarch64-pc-windows-msvc.zip` | Windows ARM64 |
| `loudnorm-v<version>-x86_64-unknown-linux-gnu.tar.gz` | Linux x64（`loudnorm.AppImage` と README。glibc 2.17 以降） |
| `loudnorm-v<version>-aarch64-unknown-linux-gnu.tar.gz` | Linux ARM64（同上） |
| `loudnorm-v<version>-x86_64-apple-darwin.zip` | macOS Intel（`loudnorm.app` と README） |
| `loudnorm-v<version>-aarch64-apple-darwin.zip` | macOS Apple シリコン（同上） |
| `loudnorm-v<version>-src.tar.gz` / `-src.zip` | ソース |
| `SHA256SUMS.txt` | 上記のチェックサム |

Linux の `loudnorm.AppImage` は `packaging/linux/make-appimage.sh`、macOS の `loudnorm.app` は `packaging/macos/Info.plist` と `assets/icon.icns` から、GitHub Actions が作ります。

`main` 以外のブランチへの push でも、`src/`、`Cargo.toml`、`Cargo.lock`、ビルドの定義（`.github/workflows/build.yml`）のいずれかが変わっていれば同じビルドとテストが走ります（リリースはしません）。プルリクエストでは、マージ後のバージョンを向き先のブランチと比べ、同じなら警告、下がっていればエラーにします。`develop` から `main` へのプルリクエストでは、同じ場合もエラーにし、マージで公開されるリリースノートの下書きをジョブサマリーに出します。
