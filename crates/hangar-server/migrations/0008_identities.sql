-- Whose account it is at a company's provider, by the provider's ID for them.
create table identities (
    id bigint generated always as identity primary key,
    person bigint not null references people on delete cascade,
    issuer text not null,
    subject text not null,
    unique (issuer, subject),
    unique (issuer, person)
);

alter table sessions
    -- None for those who signed in with a password.
    add identity bigint references identities on delete cascade,
    -- What the provider is asked with whether the person may still sign in, if it gave that.
    add refresh text,
    -- When the provider last said so.
    add checked timestamptz;

-- Has the team be those who are in this group at the provider.
alter table teams add provider_group text;
