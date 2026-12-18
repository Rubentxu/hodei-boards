// Example Cedar policy for the hosted Boards HTTP boundary (HST-01/HST-03).
// Evaluated by hodei-authz over Boards HRNs. It references only actions and
// resource types implemented by Boards and a concrete IAM principal HRN; it
// introduces no roles, groups or claims of its own.
// Declared schema boards-authz-1: entities Boards::Project,
// Boards::BacklogSource, Boards::WorkItem (Task), Boards::Document and
// Boards::Decision; Read/Write actions for each; principals Iam::User and
// Iam::ServiceAccount. Editing this file is a draft until the bundle is
// published as a new effective revision.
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
permit (
    principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice",
    action == Boards::Action::"ReadDocument",
    resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/DOC-1"
);
permit (
    principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice",
    action == Boards::Action::"ReadDecision",
    resource == Boards::Decision::"hrn:hodei:boards:global:acme:Decision/DEC-1"
);
