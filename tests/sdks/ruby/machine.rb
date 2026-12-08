# The SDK describes the computer in what it sends. Captures are public, so it sees a made-up one.
require "etc"

def Etc.uname
  { sysname: "Linux", nodename: "shop", release: "6.12.0", version: "#1 SMP", machine: "x86_64" }
end
