create table teams (
    id bigint generated always as identity primary key,
    name text not null unique,
    created timestamptz not null default now()
);

-- Each person is in one team at most, so that it is clear whose a bay counts as.
alter table people add team bigint references teams on delete set null;
create index on people (team);

-- What bays may use together, those that are stopped included. A row for a person has what applies to them instead of what applies to
-- everyone, one for a team what applies to all in it together, and one for neither what applies to each person. Null is no limit.
create table limits (
    id bigint generated always as identity primary key,
    person bigint unique references people on delete cascade,
    team bigint unique references teams on delete cascade,
    bays bigint,
    memory bigint,
    processors bigint,
    disk bigint,
    -- After how many seconds a bay is stopped that nobody uses.
    unused bigint,
    check (num_nonnulls(person, team) < 2)
);

insert into limits (person, team) values (null, null);
create unique index on limits ((true)) where person is null and team is null;
