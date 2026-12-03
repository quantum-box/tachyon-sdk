# Verified case transport model

業務意図は、案件付き要求を案件検証の有無が不明な旧経路に送らず、利用者が認識しない再送でジョブを増やさないことである。`--agent-session-id` がある場合は versioned route に 1 回送り、`202` と `verified-case-v1` marker が一致するときだけ CLI は成功扱いにする。値なしは従来経路、空文字は送信前拒否である。401 の後の更新と再送、3xx の追跡、HTTP client の retry は案件付き要求では無効である。

`VerifiedCase.tla` の `Submit` は `cli/src/ops_cli.rs` の分岐と送信に、`Respond` は `cli/src/client.rs` の non-redirecting single-attempt POST と `ops_cli.rs` の marker 判定に対応する。状態空間は案件あり／なし、7 種の status、3 種の marker、送信回数 0〜2 に限る。`check.sh` は TLC 1.7.4 の SHA-256 を検証し、4 invariant と、誤経路 2 種・redirect・401 再送・200 の許可・marker 検査欠落の 6 変異を検査する。週次 workflow は同じコマンドを実行し証拠を保存する。

TLC は抽象モデルの有界検査であり、Rust やコンパイラ、reqwest、HTTP proxy、TLS、server の実装と設定を証明しない。特に受領した marker は権限・所有権・予算の正しさの証明ではなく、異常な proxy や server によって既に起きた副作用を取り消せない。`cli/tests/coding_job_create.rs` は実 CLI とローカル HTTP サーバーを使い、本番分岐、header、404 / 405 / 401 / 503、redirect、200、marker 不在と不一致、正常な 202 を検査する。複数サーバー、認可失効、予約・精算、timeout 後の復旧と並行実行は後続 server の実装と実環境相当の検証が必要である。

実行: `bash cli/formal/verified_case/check.sh`。`TLA_JAR` を指定した場合も jar の checksum は必ず照合する。結果・状態ログ・対象 source digest は `cli/target/tla/verified_case/` に保存する。
