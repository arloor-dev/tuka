CREATE TABLE scopes (
    id INTEGER PRIMARY KEY,
    app TEXT NOT NULL, user TEXT NOT NULL, session TEXT NOT NULL, agent TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    updated_ms INTEGER NOT NULL DEFAULT 0,
    UNIQUE (app,user,session,agent)
) STRICT;
CREATE TABLE journal (
    scope INTEGER NOT NULL REFERENCES scopes(id),
    revision INTEGER NOT NULL CHECK(revision>0),
    event TEXT NOT NULL,
    run TEXT NOT NULL,
    body BLOB NOT NULL,
    PRIMARY KEY (scope,revision),
    UNIQUE (scope,event)
) STRICT, WITHOUT ROWID;
CREATE INDEX by_run ON journal(scope,run,revision);
CREATE TABLE documents (
    scope INTEGER NOT NULL REFERENCES scopes(id),
    name TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision>0),
    body BLOB NOT NULL,
    PRIMARY KEY(scope,name)
) STRICT, WITHOUT ROWID;
CREATE TABLE lanes (
    scope INTEGER PRIMARY KEY REFERENCES scopes(id),
    state BLOB NOT NULL,
    revision INTEGER NOT NULL,
    pending INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE operations (
    app TEXT NOT NULL, user TEXT NOT NULL, agent TEXT NOT NULL,
    op TEXT NOT NULL,
    fingerprint TEXT NOT NULL, issued INTEGER NOT NULL,
    session TEXT NOT NULL, item TEXT NOT NULL, run TEXT NOT NULL,
    state TEXT NOT NULL, revision INTEGER NOT NULL,
    PRIMARY KEY (app,user,agent,op)
) STRICT, WITHOUT ROWID;
CREATE INDEX operation_item ON operations(item);
CREATE INDEX operations_age ON operations(issued);
