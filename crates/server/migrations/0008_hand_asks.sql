-- 手の道の頼みと答えの記録（host の file の仕組みが残した物を、判じないで入れる）。
-- 割り当ての判じには使わない。入れた記録の上で、自動の判じを流し直して比べるために持つ。

create table hand_asks (
    -- 頼んだ側が作った id。
    id text primary key,
    at_ms integer not null,
    key text not null,
    project text not null,
    what text not null,
    minutes integer not null check (minutes > 0),
    load1 real,
    created_at text not null,
    created_by text not null
) strict;

-- 頼んだ時刻の間で引く。
create index hand_asks_at on hand_asks (at_ms);

create table hand_answers (
    seq integer primary key autoincrement,
    at_ms integer not null,
    key text not null,
    project text not null,
    how text not null check (how in ('permit', 'ahead', 'hold', 'busy', 'load')),
    -- 結んだ頼みの id（hand_asks に無い id も在る。頼みの行が刈られた後の答え）。
    ask_id text,
    what text not null,
    load1 real,
    minutes integer,
    -- 置いた割り当ての形（秒）。
    permit_from integer,
    permit_until integer,
    light integer not null default 0 check (light in (0, 1)),
    raw integer not null default 0 check (raw in (0, 1)),
    holds_pushes integer not null default 0 check (holds_pushes in (0, 1)),
    -- 種を , で並べた字。
    kinds text not null default '',
    runs integer,
    per30 integer,
    -- 頼み直す時刻（秒）と、重なった割り当ての数。
    retry_at integer,
    holding integer,
    created_at text not null,
    created_by text not null,
    check ((permit_from is null) = (permit_until is null))
) strict;

-- 同じ Key・同じ時刻・同じ形の答えは、同じ答え（2 度入れても増えない）。
create unique index hand_answers_once on hand_answers (key, at_ms, how);
-- 頼みに結んだ答えを引く。
create index hand_answers_ask on hand_answers (ask_id) where ask_id is not null;

-- 過ぎた記録を、時刻の間で引く（ListHistory）。
create index runs_at on runs (at_ms);
create index permits_from on permits (from_at);
