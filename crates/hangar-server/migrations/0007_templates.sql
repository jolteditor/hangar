-- Images under names that administrators chose.
create table templates (
    name text primary key,
    image text not null
);

-- What the owner made the bay from, which may be such a name.
alter table bays add template text not null default '';
update bays set template = coalesce(report->'bay'->>'template', '');
alter table bays alter template drop default;
