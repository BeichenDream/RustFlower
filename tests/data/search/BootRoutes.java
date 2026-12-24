// javac --release 21 -proc:none -g:none with Spring Boot 3.3.4,
// Spring Framework 6.1.13 and jakarta.servlet-api 6.0.0.
package books;

import java.io.IOException;
import java.util.EnumSet;
import java.util.List;
import jakarta.servlet.*;
import jakarta.servlet.http.*;
import org.springframework.beans.factory.annotation.Qualifier;
import org.springframework.boot.web.servlet.FilterRegistrationBean;
import org.springframework.boot.web.servlet.ServletRegistrationBean;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.context.annotation.Profile;
import org.springframework.core.Ordered;
import org.springframework.core.annotation.Order;
import org.springframework.stereotype.Component;
import org.springframework.web.filter.OncePerRequestFilter;

class BookServlet extends HttpServlet {}

class BaseFilter implements Filter {
  public void doFilter(ServletRequest req, ServletResponse res, FilterChain chain)
      throws IOException, ServletException {
    chain.doFilter(req, res);
  }
}

@Component("catalog")
@Order(-12)
class CatalogFilter extends BaseFilter {}

@Component
@Order(-1000)
class InjectedFilter extends BaseFilter {}

@Component
class MutedFilter extends BaseFilter {}

@Order(50)
class PageFilter extends BaseFilter {}

@Order(30)
class ReadFilter extends OncePerRequestFilter {
  protected void doFilterInternal(HttpServletRequest req, HttpServletResponse res, FilterChain chain)
      throws IOException, ServletException {
    chain.doFilter(req, res);
  }
}

@Configuration
public class BootRoutes {
  @Bean
  ServletRegistrationBean<BookServlet> books() {
    var bean = new ServletRegistrationBean<>(new BookServlet(), "/books/*", "*.book");
    bean.setName("library");
    return bean;
  }

  @Bean("special")
  ServletRegistrationBean<BookServlet> specialBooks() {
    var bean = new ServletRegistrationBean<BookServlet>();
    bean.setServlet(new BookServlet());
    bean.addUrlMappings("/old");
    bean.setUrlMappings(List.of("/books/special"));
    return bean;
  }

  @Bean
  ServletRegistrationBean<BookServlet> unbound() {
    return new ServletRegistrationBean<>(new BookServlet(), false);
  }

  @Bean
  @Profile("preview")
  ServletRegistrationBean<BookServlet> preview() {
    return new ServletRegistrationBean<>(new BookServlet());
  }

  @Bean
  @Profile("preview")
  FilterRegistrationBean<Filter> previewFilter() {
    var bean = new FilterRegistrationBean<Filter>((req, res, chain) -> chain.doFilter(req, res));
    bean.setOrder(-70);
    bean.setDispatcherTypes(EnumSet.allOf(DispatcherType.class));
    return bean;
  }

  @Bean
  FilterRegistrationBean<InjectedFilter> early(InjectedFilter filter) {
    var bean = new FilterRegistrationBean<>(filter);
    var alias = bean;
    alias.setOrder(100);
    bean.setOrder(Ordered.HIGHEST_PRECEDENCE);
    bean.setName("earlyBooks");
    bean.addUrlPatterns("/books/*", "/books/special");
    bean.setDispatcherTypes(DispatcherType.REQUEST, DispatcherType.FORWARD);
    return bean;
  }

  @Bean
  FilterRegistrationBean<BaseFilter> middle() {
    var bean = new FilterRegistrationBean<BaseFilter>();
    bean.setFilter(new BaseFilter());
    bean.setOrder(0);
    bean.addUrlPatterns("/discard");
    bean.setUrlPatterns(List.of("/books/*", "*.book"));
    return bean;
  }

  @Bean
  FilterRegistrationBean<BaseFilter> named() {
    var bean = new FilterRegistrationBean<>(new BaseFilter(), books());
    bean.setOrder(-300);
    return bean;
  }

  @Bean
  FilterRegistrationBean<BaseFilter> byName() {
    var bean = new FilterRegistrationBean<>(new BaseFilter());
    bean.addServletNames("special");
    bean.setDispatcherTypes(EnumSet.of(DispatcherType.ERROR));
    return bean;
  }

  @Bean
  @Order(-200)
  FilterRegistrationBean<PageFilter> last() {
    var bean = new FilterRegistrationBean<>(new PageFilter());
    bean.addUrlPatterns("/books/*");
    return bean;
  }

  @Bean
  FilterRegistrationBean<BaseFilter> afterXml() {
    var bean = new FilterRegistrationBean<>(new BaseFilter());
    bean.addUrlPatterns("/books/*");
    bean.setOrder(-40);
    bean.setMatchAfter(true);
    return bean;
  }

  @Bean
  @Order(-500)
  Filter read() {
    return new ReadFilter();
  }

  @Bean
  FilterRegistrationBean<Filter> wrapped(@Qualifier("special") ServletRegistrationBean<BookServlet> servlet) {
    var bean = new FilterRegistrationBean<Filter>();
    bean.setFilter(wrappedPage());
    bean.addServletRegistrationBeans(servlet);
    bean.setDispatcherTypes(DispatcherType.INCLUDE);
    bean.setOrder(100000);
    return bean;
  }

  @Bean
  Filter wrappedPage() {
    return new PageFilter();
  }

  @Bean
  FilterRegistrationBean<MutedFilter> disabled(MutedFilter filter) {
    var bean = new FilterRegistrationBean<>(filter);
    bean.setEnabled(false);
    return bean;
  }

  @Bean
  FilterRegistrationBean<BaseFilter> tie() {
    var bean = new FilterRegistrationBean<>(new BaseFilter());
    bean.setOrder(-12);
    bean.addUrlPatterns("/tie");
    return bean;
  }

  @Bean
  FilterRegistrationBean<BaseFilter> dynamicOrder() {
    var bean = new FilterRegistrationBean<>(new BaseFilter());
    bean.setOrder(Integer.getInteger("books.order", 7));
    bean.addUrlPatterns("/dynamic");
    return bean;
  }
}
