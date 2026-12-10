FROM mcr.microsoft.com/dotnet/sdk:10.0.405-noble@sha256:aff8e56307cc2389d1b07d60a2d9512402361d445be6e24630e1edf89ae50bcd
ENV DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1
# The SDK describes the computer in what it sends: see Machine.cs.
ENV DOTNET_PROCESSOR_COUNT=2 DOTNET_GCTotalPhysicalMemory=0x100000000
WORKDIR /app
COPY dotnet/shop.csproj dotnet/packages.lock.json ./
RUN dotnet restore --locked-mode
COPY dotnet/*.cs dotnet/run.sh ./
RUN dotnet build --no-restore --verbosity quiet --output bin
CMD ["sh", "run.sh"]
