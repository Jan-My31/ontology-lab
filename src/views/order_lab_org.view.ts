import * as UI from '@objectstack/spec/ui';

/**
 * Order Lab Org Views
 */
const orderLabOrgViews: UI.View = {
  // A views container is registered under the object it binds to: `object`
  // is its identity, so it declares no `name` or `label` of its own. The
  // label people see is the list view's, below.
  object: 'order_lab_org',
  list: {
    label: 'All Organizations',
    type: 'grid',
    columns: [
      { field: 'name' },
      { field: 'org_type' },
      { field: 'city' },
    ],
    sort: [{ field: 'name', order: 'asc' }],
    pagination: { pageSize: 25 },
  },
};

export default orderLabOrgViews;
