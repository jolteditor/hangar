-- A Kubernetes cluster is a host too, of which there is one at most. The server itself does there what a machine's host does.
alter table hosts add is_cluster boolean not null default false;
create unique index on hosts (is_cluster) where is_cluster;

alter table bays
    add processors smallint not null default 4,
    -- Whether the bay has no pod at the moment, as it is stopped. Only for bays in a cluster.
    add is_parked boolean not null default false;
