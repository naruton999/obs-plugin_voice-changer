# ボイスチェンジャー（OBS 音声フィルタ）

OBS Studio 用の音声フィルタプラグインです。マイク音声の**ピッチ**と**フォルマント**を独立に変えて、声質を手軽に変更できます。

- ピッチとフォルマントを別々に調整できる
- 声質を変えるプリセットを同梱
- 自然な声（PSOLA）を既定とし、高精細グレイン PSOLA / WSOLA / フェーズボコーダも選択できる
- 音量調整・EQ・コンプレッサー・ゲートは含まず、OBS 標準フィルタと組み合わせるシンプルな構成

## 対応環境

| 項目 | 値 |
|---|---|
| 対象 OBS | 32.2.1 以上 |
| macOS | arm64 |
| Windows | x64 |

## インストール

[GitHub Releases](https://github.com/naruton999/obs-plugin_voice-changer/releases) から最新の zip をダウンロードして展開し、次の場所に配置して OBS を再起動します。

### macOS

`obs-plugin_voice-changer-macos-arm64.zip` を展開し、`obs-plugin_voice-changer.plugin` を
`~/Library/Application Support/obs-studio/plugins/` にコピーします。

システム全体へ入れる場合は `/Library/Application Support/obs-studio/plugins/` に置きます（管理者権限が必要です）。

### Windows

`obs-plugin_voice-changer-windows-x64.zip` を展開し、`obs-plugin_voice-changer` フォルダを
`C:\ProgramData\obs-studio\plugins\` にコピーします（OBS 33 以降）。

OBS 32.x の旧配置を使う場合は次のとおりです。

| 種類 | コピー先 |
|---|---|
| DLL | `C:\Program Files\obs-studio\obs-plugins\64bit\` |
| data | `C:\Program Files\obs-studio\data\obs-plugins\obs-plugin_voice-changer\` |

`OBS_PLUGINS_PATH` を設定している場合は、そのフォルダ配下に置いても構いません。

## 使い方

1. OBS の音声ソース（マイクなど）の「フィルタ」を開きます。
2. 「＋」から「ボイスチェンジャー」を追加します。
3. プリセットを選び、「プリセットを適用」で反映します。あとはプロパティで好みに調整できます。

設定は OBS のシーンコレクションに保存されます。

### プロパティ

| 項目 | 内容 |
|---|---|
| プリセット | 同梱・追加したプリセットを選び、「プリセットを適用」で反映 |
| フォルマント独立制御 | ON のとき、フォルマントをピッチと別に設定 |
| フォルマントを有効にする | OFF でフォルマント処理をスキップ |
| ピッチ / フォルマント | -12〜+12 半音（0.1 刻み） |
| 高品質モード（フェーズボコーダ・任意） | 既定 OFF。ON でフェーズボコーダに切り替え |
| 自然な声（PSOLA） | 既定 ON（`一般女性`）。OFF で WSOLA / フェーズボコーダを使用 |
| 高精細グレイン（PSOLA） | ON のとき、PSOLA に高精細グレインエンジンを使用（`落ち着いた男性`） |
| HPF | 20〜200Hz（既定 80Hz） |
| 遅延維持バイパス | 処理を回したまま乾音を出力（乾音も同じ遅延で出力） |
| 概算遅延 / バージョン | 情報表示 |

### 同梱プリセット

| ファイル | 名前 | 内容 |
|---|---|---|
| `general-female.toml` | **一般女性（既定）** | 自然な女性声（PSOLA / ピッチ +11 / フォルマント +5） |
| `general-male.toml` | **一般男性** | 地声を整える男性用（ピッチ変更なし / HPF 80Hz） |
| `calm-male.toml` | **落ち着いた男性** | 落ち着いた印象の男性声（高精細グレイン / ピッチ -3 / フォルマント -2） |

### 調整のヒント

- 自然な女性声に近づける場合、ピッチは **+10〜+12 半音**、フォルマントは **+4〜+7 半音** が目安です。
- 声を低くする場合は、ピッチを下げるだけではなくフォルマントも少し下げると不自然さが減ります。
- 高域の調整や音量を整えたい場合は、OBS 標準の EQ・コンプレッサー・ゲインを使用してください。

### 遅延の目安

| モード | 内部遅延 | OBS の音声ブロック込み |
|---|---|---|
| PSOLA（`一般女性`） | 約 92ms | 約 113ms |
| 高精細グレイン PSOLA（`落ち着いた男性`） | 約 39.5ms | 約 61ms |
| WSOLA | 約 40ms | 約 61ms |
| フェーズボコーダ（高品質モード） | 約 43ms | 約 64ms |
| フォルマント処理 ON（WSOLA / PV） | +21ms | +21ms |
| `一般男性`（ピッチ変更なし） | 0ms | 約 21ms |

PSOLA はフォルマントをグレイン内で動かすため、別段の遅延はありません。
低遅延を重視する場合は `落ち着いた男性` か、WSOLA / フェーズボコーダを使用してください。
遅延維持バイパスを使うと、フィルタの有効・無効で遅延が変わらないようにできます。

## 注意

- **macOS**: ad-hoc 署名のみで公証していません。展開後に OBS がプラグインを読み込まない場合は、
  quarantine 属性を解除してください。

  ```bash
  xattr -dr com.apple.quarantine ~/Library/Application\ Support/obs-studio/plugins/obs-plugin_voice-changer.plugin
  ```

  システム全体へ配置した場合は `~/Library` を `/Library` に読み替えてください。

- **Windows**: 署名なしのため、SmartScreen の警告が出る場合があります。
  zip のプロパティで「ブロックの解除」を行ってください。

- アンインストールは、コピーしたプラグイン（または DLL）と data フォルダを削除するだけです。

## ライセンス

GPL-2.0-or-later
