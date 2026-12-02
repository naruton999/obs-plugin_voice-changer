# ボイスチェンジャー（OBS 音声フィルタ）

OBS Studio 用の音声フィルタプラグイン。ピッチとフォルマントを独立に制御する。

- ピッチとフォルマントを別々に調整できる
- 自然な声（PSOLA）を既定とし、WSOLA / フェーズボコーダも選択できる
- 「一般女性」「一般男性」のプリセットを同梱
- トーン EQ、コンプレッサー、ゲートを内蔵

## 対応環境

| 項目 | 値 |
|---|---|
| 対象 OBS | 32.2.1 以上 |
| macOS | arm64 |
| Windows | x64 |

## インストール

[GitHub Releases](https://github.com/naruton999/obs-plugin_voice-changer/releases) から最新の zip をダウンロードして展開し、次の場所に配置して OBS を再起動する。

### macOS

`obs-plugin_voice-changer-macos-arm64.zip` を展開し、`obs-plugin_voice-changer.plugin` を
`~/Library/Application Support/obs-studio/plugins/` にコピーする。

システム全体へ入れる場合は `/Library/Application Support/obs-studio/plugins/` に置く（管理者権限が必要）。

### Windows

`obs-plugin_voice-changer-windows-x64.zip` を展開し、`obs-plugin_voice-changer` フォルダを
`C:\ProgramData\obs-studio\plugins\` にコピーする（OBS 33 以降）。

```
C:\ProgramData\obs-studio\plugins\obs-plugin_voice-changer\
├─ obs-plugin_voice-changer.dll
└─ data\presets\
   ├─ general-female.toml
   └─ general-male.toml
```

OBS 32.x の旧配置を使う場合は次のとおり。

| 種類 | コピー先 |
|---|---|
| DLL | `C:\Program Files\obs-studio\obs-plugins\64bit\` |
| data | `C:\Program Files\obs-studio\data\obs-plugins\obs-plugin_voice-changer\` |

`OBS_PLUGINS_PATH` を設定している場合は、そのフォルダ配下に置いてもよい。

## 使い方

1. OBS の音声ソース（マイクなど）の「フィルタ」を開く。
2. 「＋」から「ボイスチェンジャー」を追加する。
3. プリセットを選び、「プリセットを適用」で反映する。以後はプロパティで調整できる。

設定は OBS のシーンコレクションに保存される。

### プロパティ

| 項目 | 内容 |
|---|---|
| プリセット | 同梱・追加したプリセットを一覧から選び、「プリセットを適用」で反映 |
| フォルマント独立制御 | ON のとき、フォルマントをピッチと別に設定 |
| フォルマントを有効にする | OFF でフォルマント処理をスキップ（遅延が約 21ms 減る） |
| ピッチ / フォルマント | -12〜+12 半音（0.1 刻み） |
| 高品質モード（フェーズボコーダ・任意） | 既定 OFF。ON で位相ロック付きフェーズボコーダに切り替え |
| 自然な声（PSOLA） | 既定 ON（`一般女性`）。OFF で WSOLA / フェーズボコーダを使用 |
| 入力ゲイン / HPF / 出力ゲイン | 各スライダー |
| トーン EQ | 低域 (250Hz) / プレゼンス (2.5kHz) / 高域 (5kHz) の ±12dB |
| コンプレッサー | ON/OFF と Threshold / Ratio / Attack / Release / Makeup |
| ゲート | ON/OFF と Threshold / Ratio / Attack / Release / Hold |
| 遅延維持バイパス | 処理を回したまま乾音を出力（乾音も同じ遅延で出力） |
| 概算遅延 / バージョン | 情報ラベル |

### プリセット

同梱プリセット:

| ファイル | 内容 |
|---|---|
| `general-female.toml` | **一般女性（既定）**。自然な女性声（PSOLA / ピッチ +11 / グレインF +5） |
| `general-male.toml` | **一般男性**。地声を整える男性用（ピッチ変更なし、軽いコンプ/EQ） |

カスタムプリセットは次のフォルダに `.toml` を置く。

| 環境 | フォルダ |
|---|---|
| macOS | `~/Library/Application Support/obs-studio/plugins/obs-plugin_voice-changer.plugin/Contents/Resources/presets/` |
| Windows（OBS 33 以降） | `C:\ProgramData\obs-studio\plugins\obs-plugin_voice-changer\data\presets\` |
| Windows（OBS 32.x / 旧配置） | `C:\Program Files\obs-studio\data\obs-plugins\obs-plugin_voice-changer\presets\` |

OBS を再起動するか、フィルターのプロパティを開き直すと一覧に反映される。
旧バージョンのプリセット（`wet-female.toml` など）が残っていると一覧に出るため、不要な `.toml` は削除する。

## 調整の目安

### 自然な女性声に近づける

男性声を女性声に近づけるとき、**ピッチだけを上げてフォルマントを据え置くと「匿名ニュース声」** になりやすい。
ピッチとフォルマントの差が大きいほど人工的に聞こえるため、次の目安で調整する。

| 項目 | 目安 | 備考 |
|---|---|---|
| ピッチ | +10〜+12 半音 | 低い男性声（F0 100〜110Hz）から 180〜210Hz へ |
| フォルマント | +4〜+7 半音 | +4.4 が標準、+7 で明るめ、+10 は限界寄り |
| 高域 EQ | +0〜+6 dB | 標準は +6。歯擦音が気になる場合は +2〜+3 に下げる |
| コンプ | ratio 2〜3 | かけすぎると「放送声」になる |

**`一般女性` が既定プリセット**（PSOLA、ピッチ +11 / グレインF +5）。
`一般男性` は地声を整える男性用（ピッチ変更なし、軽いコンプ/EQ）。
高品質モード（フェーズボコーダ）や WSOLA を使う場合は、プリセットを適用した後に
「自然な声（PSOLA）」を OFF にして手動で選択する。

### 遅延の目安

| モード | 内部遅延 | OBS の音声ブロック込み |
|---|---|---|
| PSOLA（既定 `一般女性`） | 約 92ms | 約 113ms |
| WSOLA | 約 61ms | 約 82ms |
| フェーズボコーダ（高品質モード） | 約 64ms | 約 85ms |
| `一般男性`（ピッチ変更なし） | 0ms | 約 21ms |

フォルマント処理を OFF にすると約 21ms 減る。低遅延が必要な場合は WSOLA / フェーズボコーダを使う。

## 注意

- **macOS**: ad-hoc 署名のみで公証していない。展開後に OBS がプラグインを読み込まない場合は、
  quarantine 属性を解除する。

  ```bash
  xattr -dr com.apple.quarantine ~/Library/Application\ Support/obs-studio/plugins/obs-plugin_voice-changer.plugin
  ```

  システム全体へ配置した場合は `~/Library` を `/Library` に読み替える。

- **Windows**: 署名なしのため、SmartScreen の警告が出る場合がある。
  zip のプロパティで「ブロックの解除」を行う。

- アンインストールは、コピーしたプラグイン（または DLL）と data フォルダを削除するだけ。

## ライセンス

GPL-2.0-or-later
