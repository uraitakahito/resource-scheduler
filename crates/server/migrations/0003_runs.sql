-- 回（CPU 負荷の高い命令 1 度の流し）。始まりと終わりを 1 行に持つ。歴史として残す。
-- 始めた時刻・心拍・終わりは Unix のミリ秒（窓の内の数えを数で比べるため）。記録の時刻（created_at）は resource-scheduler の字。

create table runs (
    -- 呼ぶ側が付ける回の id（同じ id の送り直しを、同じ回と読むため）。
    id text primary key,
    key text not null,
    project text not null,
    role text,
    -- 種の字（cargo・vitest など）。
    kind text not null,
    mode text not null check (mode in ('permit', 'short', 'raw', 'push')),
    at_ms integer not null,
    -- 割り当ての内の回なら、その割り当て。
    permit_id integer references permits (id),
    light integer not null default 0 check (light in (0, 1)),
    -- worktree の字のままの path（長さの覚えの鍵）と、実の path（重なる相手の回との照らし）。
    worktree text not null,
    real_worktree text not null,
    repo text,
    dir text not null,
    -- 命令の型と、長さの覚えを分ける指紋（lock・toolchain など。呼ぶ側が作る）。
    shape text not null,
    print text not null,
    -- 軽い cargo の出力先。
    target text,
    command text not null,
    -- 流す前に host で読んだ 1 分の load。
    load1 real not null,
    -- host の process（生きているかを host が確かめるための控え）。
    pid integer,
    pid_started text,
    -- 組み終えて binary を流しているだけの cargo run（host が心拍で知らせる）。
    idle integer not null default 0 check (idle in (0, 1)),
    beat_ms integer,
    ended_ms integer,
    -- 終わり方: end（命令が知らせた）・gone（終わりの知らせ無しに、process が居ないと host が確かめた）。
    ended_how text check (ended_how in ('end', 'gone')),
    seconds real,
    status integer,
    signal text,
    -- 命令が止めた訳（長さの上限・load の線）。
    stopped text,
    -- 止めきれなかった process が、まだ居る。
    stuck integer not null default 0 check (stuck in (0, 1)),
    -- cargo run の、組んだ binary が起きるまでの秒。
    built real,
    created_at text not null,
    created_by text not null,
    ended_by text,
    check ((ended_ms is null) = (ended_how is null)),
    check (permit_id is not null or mode in ('short', 'push'))
) strict;

-- 流れている回（終わりの無い回と、止めきれなかった回）。
create index runs_open on runs (kind) where ended_ms is null or stuck = 1;
-- 窓の内の数え（Key ごと）と、割り当ての内の数え。
create index runs_key_at on runs (key, at_ms);
create index runs_permit on runs (permit_id) where permit_id is not null;
-- 長さの覚え（同じ folder・型・指紋）。
create index runs_shape on runs (dir, shape, print);
