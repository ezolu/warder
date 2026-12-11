FROM maven:3.10.2-eclipse-temurin-25-noble@sha256:0785522c3d1bd828216ad5c4b4dc4f1a1bc3b24df6a9191086b7ff19b5f3ee05 AS packages
WORKDIR /app
COPY java/pom.xml ./
RUN mvn --batch-mode --quiet org.apache.maven.plugins:maven-dependency-plugin:3.9.0:copy-dependencies -DoutputDirectory=lib

FROM eclipse-temurin:25.0.5.1_2-jdk@sha256:52caa0722fa695e3a66e032aaae9d3aac46662fdb8b63dfa81456050226eed75
WORKDIR /app
COPY --from=packages /app/lib lib
COPY java/*.java java/run.sh ./
RUN javac -cp 'lib/*' -d classes *.java
CMD ["sh", "run.sh"]
