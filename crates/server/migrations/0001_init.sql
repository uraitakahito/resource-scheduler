-- resource-scheduler の表。記録（頼み・割り当て・流した回）は、この DB にだけ置く（repo にも記録にも写さない）。
-- 時刻は resource-scheduler の字（UTC・ミリ秒まで・24 字。src/db.rs の stamp）。
-- 頼み・割り当て・流した回の表は、その操作を足す PR で、次の移行として足す。

-- 設定と状態（自動で割り当てを出すか・手の道の間か・受けた線の値の組など）。値は JSON の字。
create table settings (
    name text primary key,
    value text not null,
    updated_at text not null,
    updated_by text not null
) strict;
