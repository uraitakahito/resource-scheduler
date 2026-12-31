-- 知らせ（環境の受け持ちに見てほしい出来事）。受け取った物も、歴史として残す（taken_at が入る）。

create table notices (
    id integer primary key autoincrement,
    -- 種類。runOverCap: 割り当てのいつまでを過ぎて流れていた回が、回の長さの上限を越えたので、割り当てを空けた。
    kind text not null check (kind in ('runOverCap')),
    at_ms integer not null,
    key text,
    run_id text references runs (id),
    permit_id integer references permits (id),
    created_at text not null,
    taken_at text,
    taken_by text,
    check ((taken_at is null) = (taken_by is null))
) strict;

-- 同じ回の同じ種類の知らせは 1 度だけ。
create unique index notices_once on notices (kind, run_id) where run_id is not null;
-- まだ受け取っていない知らせ。
create index notices_open on notices (id) where taken_at is null;
