-- 頼みの列。頼み（割り当てがほしいという申し出）を、頼んだ順（seq）に並べる。閉じた頼みも、歴史として残す。
-- 範囲（自動で割り当ててよい頼み）と、自動を効かせているかは、settings に持つ（名は scope・auto）。

create table asks (
    seq integer primary key autoincrement,
    -- 頼んだ側が作る id（同じ id で聞き直す）。
    id text not null unique,
    key text not null,
    project text not null,
    what text not null,
    minutes integer not null check (minutes > 0),
    light integer not null default 0 check (light in (0, 1)),
    -- 種を , で並べた字。
    kinds text not null default '',
    runs integer,
    per30 integer,
    -- waiting: 列で待っている。placed: 割り当てを置いた。withdrawn: 取り下げた。expired: 聞きに来ないので外した。
    state text not null check (state in ('waiting', 'placed', 'withdrawn', 'expired')),
    -- 最後の判じ: 環境の受け持ちの判じを待つか・自動で割り当てなかった訳・範囲の外の訳（, で並べた字）・使った load。
    keeper integer not null default 0 check (keeper in (0, 1)),
    hold text,
    outside text not null default '',
    load1 real,
    judged_ms integer,
    -- 置いた割り当てと、自動で置いたか。
    permit_id integer references permits (id),
    auto integer not null default 0 check (auto in (0, 1)),
    asked_ms integer not null,
    -- 最後に聞きに来た時刻。
    seen_ms integer not null,
    placed_ms integer,
    -- 置いた後に、頼んだ側が聞き直した時刻（受け取りの印）。
    acked_ms integer,
    closed_ms integer,
    created_at text not null,
    created_by text not null,
    closed_by text,
    -- 置いた頼みには、割り当てと置いた時刻が在る（取り消した後も、歴史として残す）。
    check (state <> 'placed' or (permit_id is not null and placed_ms is not null))
) strict;

-- 待っている頼みを、頼んだ順に引く。
create index asks_waiting on asks (seq) where state = 'waiting';
-- 自動で置いて、受け取りの印がまだ無い頼み。
create index asks_unacked on asks (placed_ms) where state = 'placed' and auto = 1 and acked_ms is null;
