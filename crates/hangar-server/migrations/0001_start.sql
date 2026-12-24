create table people (
    id bigint generated always as identity primary key,
    name text not null unique,
    -- An Argon2id hash. None until the person has chosen a password.
    password text,
    is_admin boolean not null,
    is_enabled boolean not null default true,
    created timestamptz not null default now()
);

-- Lets someone choose their password, once. Codes and tokens are kept only as SHA-256 hashes.
create table codes (
    person bigint primary key references people on delete cascade,
    hash bytea not null unique,
    expires timestamptz not null
);

create table sessions (
    id bigint generated always as identity primary key,
    person bigint not null references people on delete cascade,
    hash bytea not null unique,
    -- What the person's computer calls itself.
    computer text not null,
    created timestamptz not null default now(),
    -- To within an hour.
    used timestamptz not null default now()
);

create index on sessions (person);

-- The machines that run bays.
create table hosts (
    id bigint generated always as identity primary key,
    name text not null unique,
    -- Lets a machine join as this host, once.
    code bytea unique,
    code_expires timestamptz,
    -- None until one has joined.
    token bytea unique,
    -- What the machine last said about itself.
    machine jsonb,
    created timestamptz not null default now()
);

create table bays (
    id text primary key,
    owner bigint not null references people,
    host bigint not null references hosts,
    name text not null,
    state text not null check (state in ('creating', 'made', 'removing')),
    token bytea not null unique,
    memory bigint not null,
    -- What its host last said about it. The host knows best what the bay is.
    report jsonb,
    created timestamptz not null default now()
);

create unique index on bays (owner, name) where state <> 'removing';
create index on bays (host);
