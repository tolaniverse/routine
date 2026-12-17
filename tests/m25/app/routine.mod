# The packages are folders here, so the tests need no network.
package example.com/acme/app

need example.com/acme/shared   ../pkgs/shared
need example.com/team/json-x   ../pkgs/json-x  as jsonx  uses net("api.team.io:443")
need example.com/acme/pure     ../pkgs/pure
need example.com/acme/tools    ../pkgs/tools
