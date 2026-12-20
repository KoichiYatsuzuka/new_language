# Regulations

- Read .claude/settings.json and .claude/setting.local.json to check the permitted commands and avoid asking permissions by using the commands in the file.
- When a new grammer is implemented, an example code to check if it works must be generated in example folder. And if error pattern is implemented, an error example is also neede, whose name has "_error" at the last.
  - 例題（`examples/`）は利用者向けの見本。**ゲートのテストは別に `gate/` に書く**（`gate/README.md`・`implementation_logs/gate_speed_plan.md` D-13）。新しい文法・新しい禁止を足したら、`gate/` にも正常系（結果をコードの中で `check_eq` などで確かめる）と禁止の形（`_error`・エラーが出る行に `# expect: <段階> <種類>`）のテストを書く。`gate/` のテストは `examples/` を参照しない。
  - 「毎回」のゲート（`scripts/gates_every_time.ps1`）は `gate/` だけを見る。`examples/` はリリースのときに `scripts/check_examples.ps1` が確かめる（正常は exit 0・`_error` は非 0）。静的なエラーの種類（`TypeErrorKind`）を足したら、それを期待する `gate/` のテストも足す（`scripts/gate_kinds.ps1` が落ちる）。
- When Python implementation is updated, also update the git SHA to track and syncronize the versions between the Rust-implementation and Python-implementation.
- If running the same script(s) many times, make them .ps1 file to ease command permission.
- When VS code extension is updated, the compilation and the generation of VSIX file are required. To generate VSIX filee, run make-vsix.ps1.
- 番号の振り方は1. 大きなタスクの纏まりごとにフェーズを作り、その下位にタスクを振り分ける。この時、異存関係を意識して、前提となるタスクは手前のフェーズにする。2. フェーズとタスクごとに番号を振り分ける。タスクは1-1, 1-2, ..., 2-1, 2-2, ...とする。ファイル内で被らなければ、他のファイルと番号が被っても良い
  - ただし、フェーズに分ける必要がない時にはフェーズに無理に切り分けず、#1, #2, ...と採番する。
  - タスク番号に英字を使用することは禁止します。
  - 勝手に実行順を変えない。フェーズ完了の前提が後ろのフェーズにあった場合、実装計画が破綻している可能性があるのですぐに通告する。
  - フェーズ内で順番の変更があった場合には番号を振りなおす。新しくできたタスクを新しく採番して、若い番号のタスクを無視して始める必要がないようにする
- 実装計画書は200行以内、一行は500字以下、全部で6000字以内にする。それを超過する分は、実装済みの分を順次implementation_logsに切り出し、実装計画には概要だけを残すようにする。
- 特に指定がない限り、タスク完了ごとに順次現在のブランチでコミットを作成する。ただし、pushは行わないこと。また、masterにcommitしない。
- 掬いきれなかった選択肢はエラーにする（既定）。`match` の `_ =>` / `other =>` や `unwrap_or_default()` などの残りの分岐で、扱えない値・型・シグネチャを**黙って** `None` / `null` / `0` / 空文字列 / 既定値 / 別の表現（整数ハンドル・`"k=v"` の文字列など）に置き換えたり、要素や関数を捨てたりしない。静的に分かるものは静的エラー、実行時に分かるものは例外にする。
  - 黙って置き換えるのが仕様として正しい場合だけ例外とし、その理由をその場のコメントに書く。
  - 背景: 外部言語ブリッジの検査（`implementation_logs/ffi_value_exchange_plan.md`）で、`char*` の戻り値が `None`、JS へ渡した dict が `null`、C# の配列が整数になるなど、型検査を通ったあとで別の場所で落ちる不具合がこの形の分岐から多数見つかった。
