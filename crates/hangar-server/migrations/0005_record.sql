-- What people did. It has names rather than IDs, as it outlives those whom it tells of.
create table record (
    id bigint generated always as identity primary key,
    time timestamptz not null default now(),
    -- None if it was the server itself, or someone who isn't known.
    who text,
    address text,
    action text not null,
    about text,
    details text
);

create index on record (time);
create index on record (who, id);
create index on record (about, id);
