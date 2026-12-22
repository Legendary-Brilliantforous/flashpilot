import { SHOTS } from '../data/site'
import { t } from '../i18n'

export default function Gallery() {
  return (
    <section className="section" id="studio">
      <div className="wrap">
        <div className="section__head">
          <h2>{t('The studio')}</h2>
          <p>
            {t(
              'A frameless window with a live connection banner, a device list on the left, the operation pages in the middle and the protocol console on the right. One phone or several, running side by side.',
            )}
          </p>
        </div>

        <div className="gallery">
          {SHOTS.map((shot) => {
            // WebP variants at the two widths we actually render: the PNG
            // originals are 1280x800 and ~260-320 KB each, ten times what a
            // phone-sized screen needs.
            const base = shot.file.replace(/\.png$/, '')
            return (
              <figure className="shot" key={shot.file}>
                <picture>
                  <source
                    type="image/webp"
                    srcSet={`${base}-640.webp 640w, ${base}-1280.webp 1280w`}
                    sizes="(max-width: 760px) 100vw, (max-width: 960px) 50vw, 560px"
                  />
                  <img
                    src={shot.file}
                    alt={t('{title} view in the FlashPilot studio', {
                      title: shot.title,
                    })}
                    width={1280}
                    height={800}
                    loading="lazy"
                    decoding="async"
                  />
                </picture>
                <figcaption>
                  <b>{shot.title}</b> — {t(shot.caption)}
                </figcaption>
              </figure>
            )
          })}
        </div>
      </div>
    </section>
  )
}
