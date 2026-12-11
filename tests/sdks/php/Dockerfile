FROM composer:2.11.3@sha256:faffbcaa22e8687143d4d26d474105f78a9ab13cd2835e3292b52d2768d75e50 AS packages
WORKDIR /app
COPY php/composer.json php/composer.lock ./
RUN composer install --no-interaction --no-progress --no-scripts --ignore-platform-req=ext-*

FROM php:8.5.13-cli-trixie@sha256:e33c9c494e41d56e18c4e9609b98dbdeac68682916cd7d2917582492a6e15618
# The SDK profiles with it.
RUN pecl install excimer-1.2.6 && docker-php-ext-enable excimer
WORKDIR /app
COPY --from=packages /app/vendor vendor
COPY php/*.php ./
CMD ["php", "-d", "auto_prepend_file=/app/machine.php", "app.php"]
