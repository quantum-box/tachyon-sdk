# QX-18: 案件付き Coding Job の安全な送信経路

旧 API は未知 field を無視するため、案件 ID を既存の `/v1/agent/coding-jobs` に送るだけでは、サーバーが所有権を確認したと判断できない。別リクエストによる能力確認も、確認と作成が異なるバージョンのサーバーに到達する場合を安全に扱えない。

`--agent-session-id` を指定した要求は、専用の `POST /v1/agent/coding-jobs/verified-case-v1` に送る。確認した main の公開 proxy と upstream にこの POST は存在しない。CLI はリダイレクト、401 の自動 refresh 再送、HTTP client の自動 retry、旧 URL への fallback を行わない。応答は HTTP 202 かつ `admission_contract: "verified-case-v1"` と既存の `job` を必須とする。指定しない場合の従来経路と provider 用 `--resume-session-id` は変更しない。空 ID は送信前に拒否する。

この endpoint は現時点の server main に実装されておらず、この変更は 202 の復旧を意味しない。将来 server が endpoint を追加する際は、単なる field の存在ではなく、同じ POST 内で所有権・認可の失効、管理者の共有予算・予約、JobRun / Gateway、費用精算を保証し、未設定時は拒否する。公開 root proxy と upstream の双方に明示的に route を追加し、混在版・timeout・再送・失効・同時実行を統合検証する。旧サーバーが未知 field を無視する問題は [tachyon-apps #15095](https://github.com/quantum-box/tachyon-apps/pull/15095) でも未解消のため、別 endpoint を使う。marker はサーバーの contract を確認するものであり、すでに送信された要求の取り消しや server の実装を証明するものではない。

この CLI PR は `tachyon-sdk` main を基点とし、server の未マージ PR を含まない。version を `0.6.104` に更新する。main への統合は既存の CLI 自動 release workflow に影響するため、統合と配布は今回行わない。

この差分はサーバーの認可や金額を判定しない。CLI の transport については実際の HTTP サーバーで URI・旧版拒否・redirect・再送と認証ヘッダーを検証する。通信ライブラリ、TLS、プロキシと実サーバーの endpoint 実装は信頼境界であり、テスト結果は所有権や費用上限の証明ではない。後続の server 側の認可・費用・並行状態遷移は Verus / TLA+ と実 DB / HTTP の検証が必要である。

## 形式検証の範囲

`cli/formal/verified_case/VerifiedCase.tla` の `Submit` は `run_coding_jobs_create` の経路選択と送信、`Respond` は `post_accepted_once_no_redirect` と応答 marker の判定に対応する。有界 TLC は案件ありの専用経路、案件なしの従来経路、案件ありの送信回数、202 と一致 marker がない成功の禁止を検査し、逆の経路・redirect・401 再送・200 許可・不一致 marker 許可の 6 変異が各性質を破ることを確認する。TLC 1.7.4 は SHA-256 固定で、週次 CI に登録する。

これは抽象化した 1 要求の有限状態モデルであり、Rust 実装そのものや reqwest・プロキシ・サーバーを形式的に証明しない。実際のコードを通る HTTP 回帰テストと併せて評価する。複数利用者の同時予約、サーバーによる判定、途中切断後の回復はモデル外である。

## 検証結果

- `cargo test --locked --manifest-path cli/Cargo.toml` は成功。最後に接続切断ケースを追加した後、対象 `--test coding_job_create` を再実行して 12 件成功した。
- `cargo clippy --locked --manifest-path cli/Cargo.toml -- -D warnings` と対象 test の Clippy、Rust の format、CLI npm package の version check、ShellCheck、workflow の actionlint は成功。
- TLC 1.7.4 は各 invariant を 46 distinct states、深さ 3 で検査し、6 変異を拒否した。実行証拠と source digest は `cli/target/tla/verified_case/` に保存する。
- 実際の認証基盤・実 server・本番環境に対する送信、正常 202 の end-to-end、server 側の認可・予算の形式検証は実行していない。
