-- Whether new bays may go to the host.
alter table hosts add is_open boolean not null default true;

-- 'copying' is what a bay is being moved to. It has the same name, and becomes the bay once all is there.
alter table bays
    drop constraint bays_state_check,
    add constraint bays_state_check check (state in ('creating', 'made', 'copying', 'removing'));

drop index bays_owner_name_idx;
create unique index on bays (owner, name) where state in ('creating', 'made');
