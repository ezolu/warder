FROM ruby:4.0.10-trixie@sha256:d5115d88dd8b35eaea515d02f12c29aba5d2c4db287016914201b2f008a76476
WORKDIR /app
COPY ruby/Gemfile ruby/Gemfile.lock ./
RUN BUNDLE_FROZEN=true bundle install
COPY ruby/*.rb ./
CMD ["bundle", "exec", "ruby", "-r", "./machine.rb", "app.rb"]
