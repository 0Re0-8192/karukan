karukan(Windows 版)

入れ方
1. このフォルダを置きたい場所に置く(動かすときは uninstall してから動かし、もう一度 setup)。
2. setup.cmd を実行する(管理者の確認が 1 回出る)。
3. Win+Space で karukan を選ぶ。初回起動時に変換モデルが Hugging Face から自動ダウンロードされ、2回目以降はオフラインで使える。

外し方: uninstall.cmd

学習と設定は、このフォルダの data と config に保存される。設定の項目は
https://github.com/togatoga/karukan の docs/configuration.md を参照。

中身とライセンス(licenses フォルダに全文)
- karukan 本体: MIT / Apache-2.0
- 組み込んだライブラリとデータ(llama.cpp、Rust のクレート、Mozc 由来のデータなど): licenses\THIRD_PARTY_NOTICES.txt
- 変換モデル(初回起動時に Hugging Face から自動取得): CC BY-SA 4.0
  https://huggingface.co/OReOOreoaaaa/karukan-v3.gguf
- システム辞書(data\dict.bin): SudachiDict を元に構築、Apache-2.0(licenses\dict)