# Security policy

ibackup handles full phone backups, so security reports are taken seriously.

## Reporting a vulnerability

Please **do not open a public issue** for security problems. Use GitHub's private
vulnerability reporting instead (repository **Security** tab, then **Report a vulnerability**).

Include what you found, how to reproduce it, and the impact you expect. You should get a
reply within 7 days.

## Scope

In scope: anything that could leak backup contents, passwords or pairing data; send data
over the network; corrupt or delete a user's files; or run code from a crafted device or
backup.

Out of scope: problems in Apple's own software or in an unmodified upstream dependency
(please report those upstream, though we're glad to hear about them).
