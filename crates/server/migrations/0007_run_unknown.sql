-- 心拍が切れて、流れているか分からなくなった回の印と、その知らせ（runUnknown）を足す。

-- 分からないと見た時刻（Unix のミリ秒）。心拍が届けば消す。
alter table runs add column unknown_ms integer;

-- SQLite は表の check を替えられないので、知らせの表を作り直して、前の行を写す。
create table notices_next (
    id integer primary key autoincrement,
    kind text not null check (kind in ('runOverCap', 'askExpired', 'runUnknown')),
    at_ms integer not null,
    key text,
    run_id text references runs (id),
    permit_id integer references permits (id),
    -- 関わる頼み（asks.id）。
    ask_id text references asks (id),
    created_at text not null,
    taken_at text,
    taken_by text,
    check ((taken_at is null) = (taken_by is null))
) strict;

insert into notices_next (id, kind, at_ms, key, run_id, permit_id, ask_id, created_at, taken_at, taken_by)
select id, kind, at_ms, key, run_id, permit_id, ask_id, created_at, taken_at, taken_by from notices;

drop table notices;
alter table notices_next rename to notices;

-- 同じ回・同じ頼みの知らせは、種類ごとに 1 度だけ。
create unique index notices_once on notices (kind, run_id) where run_id is not null;
create unique index notices_once_ask on notices (kind, ask_id) where ask_id is not null;
create index notices_open on notices (id) where taken_at is null;
