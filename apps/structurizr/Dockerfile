# The C4 model, as a static site.
#
# The `site/` directory is **not** in the repository: it is produced by
# `structurizr-cli export -format static` from `docs/architecture/structurizr/workspace.dsl`,
# which is the source. Committing the export would put 3 MiB of vendored jquery, bootstrap and
# lodash into git and leave nobody sure which of the two is the truth when they disagree.
#
# Rebuild locally:
#
#     make structurizr-site            # export into apps/structurizr/site
#     docker build -t myota-new-structurizr apps/structurizr
#
# CI does the same and publishes on every merge that touches the model
# (`.github/workflows/structurizr.yml`), so the deployed site cannot be older than the model.
FROM nginx:1.27-alpine

# A config of this site's own, replacing the image default: it listens on 8080 to match the
# chart's other front ends, and carries the headers a documentation host should have. Replaces
# `/etc/nginx/nginx.conf` rather than dropping into `conf.d/`, the same way the console's does:
# the official image's default config listens on 80 and would be the one in effect otherwise.
COPY nginx.conf /etc/nginx/nginx.conf

# The exported site. A build with no `site/` produces an nginx serving a 404 for everything,
# which is a silent way to be wrong — so the build fails instead.
COPY site/ /usr/share/nginx/html/

# nginx runs as `nginx` (101) in the official image; the chart adds the emptyDir mounts that
# let the root filesystem stay read-only.
USER 101
