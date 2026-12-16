// Example Cedar policy for the hosted Boards HTTP boundary (HST-01).
// Evaluated by hodei-authz over Boards HRNs. It references only actions and
// resource types implemented by Boards and a concrete IAM principal HRN; it
// introduces no roles, groups or claims of its own.
permit (
    principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice",
    action == Boards::Action::"ReadWorkItem",
    resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1"
);
permit (
    principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice",
    action == Boards::Action::"ReadProject",
    resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/HDB"
);
permit (
    principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice",
    action == Boards::Action::"ReadSource",
    resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/home-repo-hdb"
);
