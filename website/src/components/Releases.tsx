import { RELEASES, REPO, releaseUrl } from '../data/site'
import { t } from '../i18n'

export default function Releases() {
  const latest = RELEASES[0]

  return (
    <section className="section" id="releases">
      <div className="wrap">
        <div className="section__head">
          <h2>{t('Download and install')}</h2>
          {latest && (
            <p>
              {t('Latest release')} {latest.version} — {t(latest.notes)}
            </p>
          )}
        </div>

        {latest ? (
          <>
            <article
              className="release release--latest"
              aria-labelledby="latest-release-version"
            >
              <div className="release__meta">
                <div className="release__identity">
                  <span
                    className="release__version"
                    id="latest-release-version"
                  >
                    {latest.version}
                  </span>
                  <span className="release__badge">{t('Latest')}</span>
                </div>

                <dl className="release__facts">
                  <div className="release__fact">
                    <dt>{t('Released')}</dt>
                    <dd className="release__date">
                      <time dateTime={latest.date}>{latest.date}</time>
                    </dd>
                  </div>
                  <div className="release__fact">
                    <dt>{t('Size')}</dt>
                    <dd className="release__size">{latest.size}</dd>
                  </div>
                </dl>
              </div>

              <div className="release__actions">
                <a
                  className="btn btn--primary"
                  href={releaseUrl(latest.version, latest.asset)}
                >
                  {t('Download the .deb')}
                </a>
                <div className="release__install">
                  <span className="release__label">
                    {t('Install with dpkg')}
                  </span>
                  <code className="release__cmd" dir="ltr" translate="no">
                    sudo dpkg -i {latest.asset}
                  </code>
                </div>
              </div>
            </article>

            <h3 className="release__heading">{t('All releases')}</h3>
            <ul className="release__list">
              {RELEASES.map((release) => (
                <li key={release.version}>
                  <a
                    className="release__link"
                    href={releaseUrl(release.version, release.asset)}
                  >
                    {release.version}
                  </a>
                  <span className="release__date">
                    <span className="release__label">{t('Released')}</span>
                    <time dateTime={release.date}>{release.date}</time>
                  </span>
                  <span className="release__size">
                    <span className="release__label">{t('Size')}</span>
                    <span>{release.size}</span>
                  </span>
                </li>
              ))}
            </ul>
          </>
        ) : (
          <div className="release release--empty">
            <a className="btn btn--primary" href={`${REPO}/releases`}>
              {t('View all releases on GitHub')}
            </a>
          </div>
        )}
      </div>
    </section>
  )
}
