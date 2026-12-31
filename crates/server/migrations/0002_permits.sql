-- CPU の割り当て。消した行も、歴史として残す（removed_at が入る）。
-- 始まり・いつまでは Unix の秒（重なりを数で比べるため）。記録の時刻（created_at・removed_at）は resource-scheduler の字。

create table permits (
    id integer primary key autoincrement,
    -- 割り当てを受けるメンバーの Key。
    key text not null,
    -- 割り当てた者の project の名。
    project text not null,
    what text not null,
    from_at integer not null,
    until_at integer not null check (until_at > from_at),
    light integer not null default 0 check (light in (0, 1)),
    raw integer not null default 0 check (raw in (0, 1)),
    holds_pushes integer not null default 0 check (holds_pushes in (0, 1)),
    -- 種を , で並べた字（cargo,vitest）。空なら、種を絞らない。
    kinds text not null default '',
    runs integer,
    per30 integer,
    created_at text not null,
    created_by text not null,
    removed_at text,
    -- 消し方（end・cancel）。
    removed_how text check (removed_how in ('end', 'cancel')),
    removed_by text,
    check ((removed_at is null) = (removed_how is null))
) strict;

-- 効いている割り当て（消していない物）を、いつまでで引く。
create index permits_live on permits (until_at) where removed_at is null;
