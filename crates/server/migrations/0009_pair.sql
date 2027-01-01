-- 名指しの割り当てと、回の形・上限・load の最大（0.6.0。local-91 の C）。
-- 足すだけ（前の行は既定の値で読む）。この移しを当てた DB は、前のバージョン（0.5.0 まで）では開けない（sqlx の Migrator の既定）。
-- 戻す時は、入れ替えの前に取った DB の控えから戻す。

-- 名指しの割り当て（重なる間は内の回を軽い形で流す条件で、ほかの重ねてよい割り当て 1 つと重ねてよい）。
alter table permits add column pair integer not null default 0 check (pair in (0, 1));

-- 軽い形で流した回（host が形を読み、軽い形だった）。
alter table runs add column shaped integer not null default 0 check (shaped in (0, 1));
-- 始める時に決めた、この回の長さの上限（秒。名指しの割り当ての回だけ。無ければ既定の上限）。
alter table runs add column cap_secs integer;
-- 流れている間の 1 分の load の最大（始まりと心拍で読んだ物）。
alter table runs add column load_max real;
