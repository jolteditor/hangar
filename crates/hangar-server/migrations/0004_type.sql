-- Whether the bay is a container, which only a cluster has. The others are VMs.
alter table bays add is_container boolean not null default false;
