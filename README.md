# resource-scheduler

1 台の Mac の上で、HUMAN と AI のメンバーが流す CPU 負荷の高い命令（build・試験など）に、資源の割り当てを出すサーバー。頼みの列・割り当て・流した回を SQLite に持ち、host の計測（Prometheus）を読んで、今流してよいかを判じる。初めは CPU の割り当てだけを扱う。API は Smithy で定め、roster が呼ぶ。作りかけです。

A local-only server that hands out resource allocations for CPU-heavy commands (builds, test runs) started by one person and their AI agents on a single Mac. It keeps the request queue, allocations and runs in SQLite, reads host metrics from Prometheus, and decides whether a command may start now. It starts with CPU allocations only. The API is defined in Smithy and called by roster. Work in progress.
