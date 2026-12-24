-- What is kept of bays for when something happens to them. A backup outlives its bay.
create table backups (
    id text primary key,
    -- None once the person is gone, and then the backup goes as well.
    owner bigint references people on delete set null,
    -- The ID of the bay, and the name that it had.
    bay text not null,
    name text not null,
    state text not null check (state in ('making', 'made', 'removing')),
    -- Whether it is a snapshot of the bay's volume, which the cluster keeps. The others are in the server's storage.
    is_snapshot boolean not null,
    -- What the bay was.
    template text not null,
    architecture text,
    memory bigint not null,
    processors smallint not null,
    disk bigint,
    is_container boolean not null,
    -- How many bytes it takes in the storage.
    size bigint,
    created timestamptz not null default now(),
    -- Since when there is no such bay any more.
    orphaned timestamptz
);

create index on backups (bay, created);
create index on backups (owner);

-- Whether the bay has run since its last backup, so that there may be something new in it.
alter table bays add is_changed boolean not null default true;
